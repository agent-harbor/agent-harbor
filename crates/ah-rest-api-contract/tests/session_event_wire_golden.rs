// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire compatibility of `SessionEvent` across one fleet pin
//! (`specs/Live-Upgrades.md` LU-AREQ7, `specs/Session-Events.md` § Wire
//! compatibility of the SSZ union).
//!
//! Runners send the daemon `SessionEvent`s as raw SSZ, and a runner of the
//! previous pin keeps running through a daemon hand-over (and the reverse
//! after a rollback). `fixtures/session_event_ssz_golden.txt` holds the SSZ
//! bytes that the build of the fleet's current pin writes for one sample of
//! every variant it knows. This build must decode each of them to the same
//! sample (old writer, new reader) and write each sample to exactly the same
//! bytes (new writer, old reader). A field inserted into, removed from or
//! retyped in a shipped variant, or a variant inserted before another, fails
//! both. A variant the golden lacks must come after every variant it has.
//!
//! The samples give nested structs contents and enums their last variant, so
//! a field added to a nested struct, or a variant inserted into an enum before
//! the last, changes the bytes too.
//!
//! The fixture is extended, never edited. When a pin is cut, check out the
//! pin's own commit and run only `append_new_variants_when_asked` with
//! `AH_SESSION_EVENT_GOLDEN_APPEND` set to that build's description (for
//! example `build 1234abcd (fleet pin 13)`). It appends the variants the
//! fixture lacks, as that build writes them, under that header; commit the
//! result to the integration branch. From then on every later build must
//! interoperate with that pin. Existing lines are never rewritten, so a change
//! to one is a reviewed edit of the fixture.
//!
//! No mocks: the real contract types and their real SSZ derives.

use ah_rest_api_contract::link_map::{LinkSpan, LinkTarget};
use ah_rest_api_contract::*;
use ssz::{Decode, Encode};
use std::collections::BTreeMap;
use std::path::PathBuf;

const GOLDEN_APPEND_ENV: &str = "AH_SESSION_EVENT_GOLDEN_APPEND";

fn golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/session_event_ssz_golden.txt")
}

fn plan_entry() -> SessionPlanEntry {
    SessionPlanEntry {
        content: b"content".to_vec(),
        priority: b"high".to_vec(),
        status: b"pending".to_vec(),
    }
}

fn link_span() -> LinkSpan {
    LinkSpan {
        kind: 1,
        start: 2,
        end: 3,
        line: 4,
        anchor_byte: 5,
        targets: vec![LinkTarget {
            path: b"path".to_vec(),
            exists: true,
            is_dir: true,
            modified_in_session: true,
            line: 6,
            col: 7,
        }],
    }
}

fn token_usage() -> TokenUsage {
    TokenUsage {
        source: TokenUsageSource::TokenizerEstimate,
        input_tokens: Some(11),
        output_tokens: Some(12),
        total_tokens: Some(13),
        input_cached_tokens: Some(14),
        cache_read_input_tokens: Some(15),
        cache_creation_input_tokens: Some(16),
        cache_creation_ephemeral_5m_input_tokens: Some(17),
        cache_creation_ephemeral_1h_input_tokens: Some(18),
        cache_write_tokens: Some(19),
        cached_content_tokens: Some(20),
        input_audio_tokens: Some(21),
        output_audio_tokens: Some(22),
        output_reasoning_tokens: Some(23),
        output_thoughts_tokens: Some(24),
        accepted_prediction_tokens: Some(25),
        rejected_prediction_tokens: Some(26),
        tool_use_prompt_tokens: Some(27),
        server_web_search_requests: Some(28),
        modality_details: vec![ModalityTokenUsage {
            phase: TokenUsagePhase::ToolInput,
            modality: b"image".to_vec(),
            tokens: 29,
        }],
        raw_provider_usage_json: Some(b"{\"raw\":1}".to_vec()),
    }
}

fn llm_capture() -> SessionLlmRequestCapture {
    SessionLlmRequestCapture {
        session_id: Some(b"capture_session".to_vec()),
        task_id: Some(b"capture_task".to_vec()),
        provider_host: Some(b"capture_host".to_vec()),
        cache_observation: Some(b"capture_cache".to_vec()),
        exchange_id: Some(b"capture_exchange".to_vec()),
    }
}

/// One sample of every variant, by variant name. Each field gets a distinct
/// non-default value, so a reordered field changes the bytes too; nested
/// structs have contents and enums their last variant (see the header).
fn samples() -> Vec<(&'static str, SessionEvent)> {
    vec![
        (
            "Status",
            SessionEvent::Status(SessionStatusEvent {
                status: SessionStatus::Reclaimed,
                timestamp: 3,
            }),
        ),
        (
            "Log",
            SessionEvent::Log(SessionLogEvent {
                level: SessionLogLevel::Error,
                message: b"message".to_vec(),
                tool_execution_id: Some(b"tool_execution_id".to_vec()),
                timestamp: 7,
            }),
        ),
        (
            "Error",
            SessionEvent::Error(SessionErrorEvent {
                message: b"message".to_vec(),
                timestamp: 9,
            }),
        ),
        (
            "Thought",
            SessionEvent::Thought(SessionThoughtEvent {
                thought: b"thought".to_vec(),
                reasoning: Some(b"reasoning".to_vec()),
                timestamp: 12,
            }),
        ),
        (
            "ToolUse",
            SessionEvent::ToolUse(SessionToolUseEvent {
                tool_name: b"tool_name".to_vec(),
                tool_args: b"tool_args".to_vec(),
                tool_execution_id: b"tool_execution_id".to_vec(),
                status: SessionToolStatus::Failed,
                timestamp: 17,
            }),
        ),
        (
            "ToolResult",
            SessionEvent::ToolResult(SessionToolResultEvent {
                tool_name: b"tool_name".to_vec(),
                tool_output: b"tool_output".to_vec(),
                tool_execution_id: b"tool_execution_id".to_vec(),
                status: SessionToolStatus::Failed,
                exit_code: 22,
                output_metrics_json: Some(b"output_metrics_json".to_vec()),
                pipeline_stages_json: Some(b"pipeline_stages_json".to_vec()),
                timestamp: 25,
            }),
        ),
        (
            "FileEdit",
            SessionEvent::FileEdit(SessionFileEditEvent {
                file_path: b"file_path".to_vec(),
                lines_added: 27,
                lines_removed: 28,
                description: Some(b"description".to_vec()),
                timestamp: 30,
            }),
        ),
        (
            "FileRead",
            SessionEvent::FileRead(SessionFileReadEvent {
                file_path: b"file_path".to_vec(),
                start_line: Some(32),
                end_line: Some(33),
                timestamp: 34,
            }),
        ),
        (
            "Diff",
            SessionEvent::Diff(SessionDiffEvent {
                path: b"path".to_vec(),
                tool_execution_id: Some(b"tool_execution_id".to_vec()),
                old_text: Some(b"old_text".to_vec()),
                new_text: Some(b"new_text".to_vec()),
                old_text_head: Some(b"old_text_head".to_vec()),
                old_text_tail: Some(b"old_text_tail".to_vec()),
                new_text_head: Some(b"new_text_head".to_vec()),
                new_text_tail: Some(b"new_text_tail".to_vec()),
                truncated: true,
                full_diff_url: Some(b"full_diff_url".to_vec()),
                timestamp: 45,
            }),
        ),
        (
            "UserInput",
            SessionEvent::UserInput(SessionUserInputEvent {
                content: b"content".to_vec(),
                input_type: b"input_type".to_vec(),
                user_id: Some(b"user_id".to_vec()),
                user_name: Some(b"user_name".to_vec()),
                timestamp: 50,
            }),
        ),
        (
            "Plan",
            SessionEvent::Plan(SessionPlanEvent {
                entries: vec![plan_entry()],
                is_update: true,
                timestamp: 53,
            }),
        ),
        (
            "TurnComplete",
            SessionEvent::TurnComplete(SessionTurnCompleteEvent {
                stop_reason: b"stop_reason".to_vec(),
                input_tokens: 55,
                output_tokens: 56,
                timestamp: 57,
            }),
        ),
        (
            "Workspace",
            SessionEvent::Workspace(SessionWorkspaceEvent {
                status: WorkspaceStatus::Error,
                mount_path: Some(b"mount_path".to_vec()),
                working_copy_mode: Some(b"working_copy_mode".to_vec()),
                provider: Some(b"provider".to_vec()),
                error: Some(b"error".to_vec()),
                timestamp: 63,
            }),
        ),
        (
            "SubAgent",
            SessionEvent::SubAgent(SessionSubAgentEvent {
                sub_agent_id: b"sub_agent_id".to_vec(),
                parent_session_id: b"parent_session_id".to_vec(),
                inner_event: b"inner_event".to_vec(),
                timestamp: 67,
            }),
        ),
        (
            "Delegation",
            SessionEvent::Delegation(SessionDelegationEvent {
                kind: b"kind".to_vec(),
                description: Some(b"description".to_vec()),
                active_sub_agents: 70,
                total_sub_agents: 71,
                payload: Some(b"payload".to_vec()),
                timestamp: 73,
            }),
        ),
        (
            "Orchestration",
            SessionEvent::Orchestration(SessionOrchestrationEvent {
                kind: b"kind".to_vec(),
                target_session_id: Some(b"target_session_id".to_vec()),
                description: Some(b"description".to_vec()),
                payload: Some(b"payload".to_vec()),
                timestamp: 78,
            }),
        ),
        (
            "LlmRequest",
            SessionEvent::LlmRequest(SessionLlmRequestEvent {
                model: b"model".to_vec(),
                message_count: 80,
                response_summary: b"response_summary".to_vec(),
                has_tool_calls: true,
                usage: Some(std::sync::Arc::new(token_usage())),
                serving_credential_account: Some(b"serving_credential_account".to_vec()),
                is_session_tied: true,
                timestamp: 86,
                capture: Some(std::sync::Arc::new(llm_capture())),
            }),
        ),
        (
            "ContextFiles",
            SessionEvent::ContextFiles(SessionContextFilesEvent {
                kind: b"kind".to_vec(),
                files: b"files".to_vec(),
                total_count: 90,
                timestamp: 91,
            }),
        ),
        (
            "FleetFence",
            SessionEvent::FleetFence(SessionFleetFenceEvent {
                kind: b"kind".to_vec(),
                fence_id: b"fence_id".to_vec(),
                hosts: vec![b"hosts_a".to_vec(), b"hosts_b".to_vec()],
                duration_ms: Some(95),
                message: Some(b"message".to_vec()),
                timestamp: 97,
            }),
        ),
        (
            "FleetHost",
            SessionEvent::FleetHost(SessionFleetHostEvent {
                kind: b"kind".to_vec(),
                host: b"host".to_vec(),
                os: b"os".to_vec(),
                command: Some(b"command".to_vec()),
                exit_code: Some(102),
                output: Some(b"output".to_vec()),
                stream: Some(b"stream".to_vec()),
                message: Some(b"message".to_vec()),
                timestamp: 106,
            }),
        ),
        (
            "SessionStarted",
            SessionEvent::SessionStarted(SessionStartedEvent {
                associated_account: Some(b"associated_account".to_vec()),
                associated_provider: Some(b"associated_provider".to_vec()),
                llm_policy: Some(b"llm_policy".to_vec()),
                timestamp: 110,
            }),
        ),
        (
            "SessionAwaitingInput",
            SessionEvent::SessionAwaitingInput(SessionAwaitingInputEvent {
                request: b"request".to_vec(),
                timestamp: 112,
            }),
        ),
        (
            "SessionResumed",
            SessionEvent::SessionResumed(SessionResumedEvent {
                deliverer: SessionDeliverer::Unknown,
                participant_id: Some(b"participant_id".to_vec()),
                associated_account: Some(b"associated_account".to_vec()),
                timestamp: 116,
            }),
        ),
        (
            "SessionEnded",
            SessionEvent::SessionEnded(SessionEndedEvent {
                outcome: SessionEndOutcome::Cancelled,
                timestamp: 118,
            }),
        ),
        (
            "ProxyCredentialRotated",
            SessionEvent::ProxyCredentialRotated(SessionProxyCredentialRotatedEvent {
                upstream_request_id: b"upstream_request_id".to_vec(),
                provider: b"provider".to_vec(),
                account_rotated_to: b"account_rotated_to".to_vec(),
                trigger_status: 122,
                timestamp: 123,
            }),
        ),
        (
            "ProxyRateLimitAbsorbed",
            SessionEvent::ProxyRateLimitAbsorbed(SessionProxyRateLimitAbsorbedEvent {
                upstream_request_id: b"upstream_request_id".to_vec(),
                attempts: 125,
                cumulative_wait_ms: 126,
                timestamp: 127,
            }),
        ),
        (
            "DispatcherRestarted",
            SessionEvent::DispatcherRestarted(SessionDispatcherRestartedEvent {
                campaign_id: b"campaign_id".to_vec(),
                restart_seq: 129,
                timestamp: 130,
            }),
        ),
        (
            "AntiHaltingResumeConfirmed",
            SessionEvent::AntiHaltingResumeConfirmed(SessionAntiHaltingResumeConfirmedEvent {
                intervention_id: b"intervention_id".to_vec(),
                stall_type: b"stall_type".to_vec(),
                timestamp: 133,
            }),
        ),
        (
            "SessionLeadershipMigrated",
            SessionEvent::SessionLeadershipMigrated(SessionLeadershipMigratedEvent {
                source_executor: b"source_executor".to_vec(),
                target_executor: b"target_executor".to_vec(),
                target_os: b"target_os".to_vec(),
                flushed_seq: 137,
                associated_account: Some(b"associated_account".to_vec()),
                timestamp: 139,
            }),
        ),
        (
            "AgentQuestion",
            SessionEvent::AgentQuestion(SessionAgentQuestionEvent {
                request: b"request".to_vec(),
                kind: SessionAgentQuestionKind::Confirmation,
                prompt: b"prompt".to_vec(),
                options_json: b"options_json".to_vec(),
                timestamp: 144,
            }),
        ),
        (
            "Participant",
            SessionEvent::Participant(SessionParticipantEvent {
                participant_id: b"participant_id".to_vec(),
                kind: ParticipantKind::System,
                display_name: b"display_name".to_vec(),
                ah_user_id: Some(b"ah_user_id".to_vec()),
                trust: ParticipantTrust::Untrusted,
                transition: ParticipantTransition::Left,
                origin_channel: Some(b"origin_channel".to_vec()),
                origin_platform_handle: Some(b"origin_platform_handle".to_vec()),
                origin_peer_session_id: Some(b"origin_peer_session_id".to_vec()),
                timestamp: 154,
            }),
        ),
        (
            "ContextInjection",
            SessionEvent::ContextInjection(SessionContextInjectionEvent {
                tag: ContextInjectionTag::Attribution,
                participant_id: Some(b"participant_id".to_vec()),
                text: b"text".to_vec(),
                timestamp: 158,
            }),
        ),
        (
            "LoginRequired",
            SessionEvent::LoginRequired(SessionLoginRequiredEvent {
                request: b"request".to_vec(),
                provider: b"provider".to_vec(),
                surface: b"surface".to_vec(),
                timestamp: 162,
            }),
        ),
        (
            "LinkSpans",
            SessionEvent::LinkSpans(crate::link_map::SessionLinkSpansEvent {
                source: 163,
                spans: vec![link_span()],
                timestamp: 165,
            }),
        ),
        (
            "SessionWaitingForRateLimitReset",
            SessionEvent::SessionWaitingForRateLimitReset(SessionWaitingForRateLimitResetEvent {
                account: b"account".to_vec(),
                provider: Some(b"provider".to_vec()),
                limit_window: Some(b"limit_window".to_vec()),
                reset_at_ms: 169,
                wait_seconds: 170,
                mode: b"mode".to_vec(),
                timestamp: 172,
            }),
        ),
        (
            "SessionRateLimitWaitCompleted",
            SessionEvent::SessionRateLimitWaitCompleted(SessionRateLimitWaitCompletedEvent {
                account: b"account".to_vec(),
                outcome: b"outcome".to_vec(),
                timestamp: 175,
            }),
        ),
        (
            "SessionAccountSwitched",
            SessionEvent::SessionAccountSwitched(SessionAccountSwitchedEvent {
                from_account: Some(b"from_account".to_vec()),
                to_account: b"to_account".to_vec(),
                provider: Some(b"provider".to_vec()),
                reason: b"reason".to_vec(),
                timestamp: 180,
            }),
        ),
        (
            "PriorityChanged",
            SessionEvent::PriorityChanged(SessionPriorityChangedEvent {
                from: ah_domain_types::SessionPriority::Low,
                to: ah_domain_types::SessionPriority::Low,
                by: b"by".to_vec(),
                timestamp: 184,
            }),
        ),
        (
            "LlmTraffic",
            SessionEvent::LlmTraffic(SessionLlmTrafficEvent {
                exchange_id: b"exchange_id".to_vec(),
                part: b"part".to_vec(),
                chunk_index: 187,
                chunk_count: 188,
                head: b"head".to_vec(),
                body: b"body".to_vec(),
                timestamp: 191,
            }),
        ),
        (
            "LlmTrafficCapReached",
            SessionEvent::LlmTrafficCapReached(SessionLlmTrafficCapReachedEvent {
                captured_bytes: 192,
                max_bytes: 193,
                dropped_exchange_id: b"dropped_exchange_id".to_vec(),
                timestamp: 195,
            }),
        ),
        (
            "ProxySilence",
            SessionEvent::ProxySilence(SessionProxySilenceEvent {
                incident_id: b"incident_id".to_vec(),
                state: b"state".to_vec(),
                class: b"class".to_vec(),
                exchange_id: b"exchange_id".to_vec(),
                detail: b"detail".to_vec(),
                linked_intervention_id: b"linked_intervention_id".to_vec(),
                silent_ms: 202,
                threshold_ms: 203,
                unattended: true,
                timestamp: 205,
            }),
        ),
        (
            "InvestigationVerdict",
            SessionEvent::InvestigationVerdict(SessionInvestigationVerdictEvent {
                incident_id: b"incident_id".to_vec(),
                verdict: b"verdict".to_vec(),
                mechanism: b"mechanism".to_vec(),
                detector: b"detector".to_vec(),
                missing_evidence: b"missing_evidence".to_vec(),
                issue: b"issue".to_vec(),
                investigation_session_id: b"investigation_session_id".to_vec(),
                duration_ms: 213,
                timestamp: 214,
            }),
        ),
        (
            "SessionAwaitingInputKind",
            SessionEvent::SessionAwaitingInputKind(SessionAwaitingInputKindEvent {
                request: b"request".to_vec(),
                timestamp: 216,
                kind: AwaitingInputKind::Unknown,
            }),
        ),
        (
            "SessionActivityObservation",
            SessionEvent::SessionActivityObservation(SessionActivityObservationEvent {
                name: b"name".to_vec(),
                payload: b"payload".to_vec(),
                timestamp: 220,
            }),
        ),
        (
            "SessionGitCommitAttributed",
            SessionEvent::SessionGitCommitAttributed(SessionGitCommitAttributedEvent {
                session_id: b"session_id".to_vec(),
                repo_fingerprint: b"repo_fingerprint".to_vec(),
                project_fingerprint: b"project_fingerprint".to_vec(),
                commit_sha: b"commit_sha".to_vec(),
                parent_shas: vec![b"parent_shas_a".to_vec(), b"parent_shas_b".to_vec()],
                authored_at: b"authored_at".to_vec(),
                lines_added: 228,
                lines_removed: 229,
                doc_lines_delta: -230,
                timestamp: 231,
            }),
        ),
        (
            "SessionPullRequestAttributed",
            SessionEvent::SessionPullRequestAttributed(SessionPullRequestAttributedEvent {
                session_id: b"session_id".to_vec(),
                repo_fingerprint: b"repo_fingerprint".to_vec(),
                forge_kind: BadgeForgeKind::Other,
                pr_number: 235,
                head_sha: b"head_sha".to_vec(),
                state: BadgePullRequestState::Merged,
                observed_at: b"observed_at".to_vec(),
                timestamp: 239,
            }),
        ),
        (
            "SessionRepoInventorySample",
            SessionEvent::SessionRepoInventorySample(SessionRepoInventorySampleEvent {
                session_id: b"session_id".to_vec(),
                repo_fingerprint: b"repo_fingerprint".to_vec(),
                tracked_code_loc: 242,
                tracked_doc_loc: 243,
                tracked_test_count: Some(244),
                timestamp: 245,
            }),
        ),
        (
            "SessionDeepResearchCompleted",
            SessionEvent::SessionDeepResearchCompleted(SessionDeepResearchCompletedEvent {
                session_id: b"session_id".to_vec(),
                provider: DeepResearchProvider::Other,
                brief_id: b"brief_id".to_vec(),
                completed_at: b"completed_at".to_vec(),
                timestamp: 250,
            }),
        ),
        (
            "SessionGitCommitPatchId",
            SessionEvent::SessionGitCommitPatchId(SessionGitCommitPatchIdEvent {
                session_id: b"session_id".to_vec(),
                repo_fingerprint: b"repo_fingerprint".to_vec(),
                commit_sha: b"commit_sha".to_vec(),
                patch_id_sha256: b"patch_id_sha256".to_vec(),
                timestamp: 1000,
            }),
        ),
        (
            "AgentCacheReport",
            SessionEvent::AgentCacheReport(SessionAgentCacheReportEvent {
                warm: true,
                ttl_secs: Some(3600),
                expires_at: Some(1_800_003_600),
                recache_tokens_if_cold: Some(45_000),
                timestamp: 1_800_000_000_000,
            }),
        ),
        (
            "LlmUsage",
            SessionEvent::LlmUsage(SessionLlmUsageEvent {
                request_id: b"request_id".to_vec(),
                role: b"role".to_vec(),
                model: b"model".to_vec(),
                usage: Some(std::sync::Arc::new(token_usage())),
                estimated: true,
                source: b"source".to_vec(),
                account: Some(b"account".to_vec()),
                window_headers: Some(b"{\"window\":\"1\"}".to_vec()),
                session_id: Some(b"session_id".to_vec()),
                provider_host: Some(b"provider_host".to_vec()),
                started_at_ms: 1001,
                completed_at_ms: 1002,
                timestamp: 1003,
                // JSON only: the shipped SSZ layout has no such field, so an
                // SSZ round trip reads 0 (see
                // `the_first_usage_time_is_json_only_and_keeps_the_pinned_layout`).
                first_usage_at_ms: 0,
                // JSON only, like the time above: an SSZ round trip reads None.
                context_window_tokens: None,
                // JSON only too (see
                // `the_record_number_is_json_only_and_keeps_the_pinned_layout`).
                number: None,
            }),
        ),
        (
            "AgentSessionReport",
            SessionEvent::AgentSessionReport(SessionAgentSessionReportEvent {
                agent: b"agent".to_vec(),
                native_session_id: b"native_session_id".to_vec(),
                total_cost_micro_usd: Some(1_234_567),
                resumed: true,
                timestamp: 1_800_000_000_000,
                source: b"source".to_vec(),
            }),
        ),
        (
            "LlmUsageTiming",
            SessionEvent::LlmUsageTiming(SessionLlmUsageTimingEvent {
                request_id: b"request_id".to_vec(),
                first_usage_at_ms: 1004,
                timestamp: 1003,
            }),
        ),
        (
            "ApprovalRequired",
            SessionEvent::ApprovalRequired(SessionApprovalRequiredEvent {
                request: b"request".to_vec(),
                category: b"publication.approve".to_vec(),
                summary: b"summary".to_vec(),
                timestamp: 1005,
            }),
        ),
        (
            "SessionGitCommitMessageDigest",
            SessionEvent::SessionGitCommitMessageDigest(SessionGitCommitMessageDigestEvent {
                session_id: b"session_id".to_vec(),
                repo_fingerprint: b"repo_fingerprint".to_vec(),
                commit_sha: b"commit_sha".to_vec(),
                message_digest_sha256: b"message_digest_sha256".to_vec(),
                timestamp: 1006,
            }),
        ),
        (
            "SpendWarning",
            SessionEvent::SpendWarning(SessionSpendWarningEvent {
                scope: b"scope".to_vec(),
                window: b"window".to_vec(),
                unit: b"unit".to_vec(),
                limit: 1007,
                spent: 1008,
                soft_warn_percent: 80,
                timestamp: 1009,
            }),
        ),
        (
            "BudgetCircuitBreakerTripped",
            SessionEvent::BudgetCircuitBreakerTripped(SessionBudgetCircuitBreakerTrippedEvent {
                scope: b"scope".to_vec(),
                window: b"window".to_vec(),
                unit: b"unit".to_vec(),
                limit: 1010,
                spent: 1011,
                hard_limit_percent: 100,
                suggested_top_up: 1012,
                tripped_at_ms: 1013,
                timestamp: 1014,
            }),
        ),
        (
            "BudgetOverrideApproved",
            SessionEvent::BudgetOverrideApproved(SessionBudgetOverrideApprovedEvent {
                override_id: b"override".to_vec(),
                scope: b"scope".to_vec(),
                window: b"window".to_vec(),
                unit: b"unit".to_vec(),
                delta: 1015,
                new_limit: 1016,
                approved_by: b"approver".to_vec(),
                reason: b"reason".to_vec(),
                timestamp: 1017,
            }),
        ),
        (
            "SessionPullRequestMergeObserved",
            SessionEvent::SessionPullRequestMergeObserved(SessionPullRequestMergeObservedEvent {
                session_id: b"session_id".to_vec(),
                repo_fingerprint: b"repo_fingerprint".to_vec(),
                forge_kind: BadgeForgeKind::Other,
                pr_number: 1018,
                head_sha: b"head_sha".to_vec(),
                evidence: BadgeMergeEvidence::CombinedPatchId,
                timestamp: 1019,
            }),
        ),
        (
            "SessionPullRequestBaseBranch",
            SessionEvent::SessionPullRequestBaseBranch(SessionPullRequestBaseBranchEvent {
                session_id: b"session_id".to_vec(),
                repo_fingerprint: b"repo_fingerprint".to_vec(),
                forge_kind: BadgeForgeKind::Other,
                pr_number: 1020,
                base_branch: b"base_branch".to_vec(),
                timestamp: 1021,
            }),
        ),
        (
            "PreventedHalts",
            // Not in the fixture (no fleet pin shipped it), so its sample
            // follows the current layout: the nested leaves filled in.
            SessionEvent::PreventedHalts(SessionPreventedHaltsEvent {
                count: 1022,
                leaves: vec![SessionPreventedHaltLeafCount {
                    leaf: b"leaf".to_vec(),
                    count: 1022,
                }],
                timestamp: 1023,
            }),
        ),
        (
            "RunnerReport",
            SessionEvent::RunnerReport(SessionRunnerReportEvent {
                report_json: b"report_json".to_vec(),
                timestamp: 1024,
            }),
        ),
        (
            "SessionAccountHandoff",
            SessionEvent::SessionAccountHandoff(SessionAccountHandoffEvent {
                handoff: b"{\"associated_account\":\"account\"}".to_vec(),
                timestamp: 1025,
            }),
        ),
        (
            "CommandHandedToPerson",
            SessionEvent::CommandHandedToPerson(SessionCommandHandedToPersonEvent {
                command: SessionHandedOverCommand {
                    id: b"cmd-1".to_vec(),
                    command_line: b"command_line".to_vec(),
                    classification: b"classification".to_vec(),
                    reason: b"reason".to_vec(),
                    last_output: vec![b"line 1".to_vec(), b"line 2".to_vec()],
                    pty: b"pty".to_vec(),
                },
                ts: 1026,
            }),
        ),
        (
            "CommandReturned",
            SessionEvent::CommandReturned(SessionCommandReturnedEvent {
                command_id: b"cmd-1".to_vec(),
                outcome: CommandReturnOutcome::Killed,
                exit_status: Some(1027),
                last_output: vec![b"line 3".to_vec()],
                ts: 1028,
            }),
        ),
        (
            "ProxyRateLimitAbsorbedReason",
            SessionEvent::ProxyRateLimitAbsorbedReason(SessionProxyRateLimitAbsorbedReasonEvent {
                upstream_request_id: b"upstream_request_id".to_vec(),
                reason: ProxyHoldReason::Overload,
                timestamp: 1029,
            }),
        ),
        (
            "SessionResumedKind",
            SessionEvent::SessionResumedKind(SessionResumedKindEvent {
                kind: AwaitingInputKind::Unknown,
                timestamp: 1030,
            }),
        ),
        (
            "SessionSupervision",
            SessionEvent::SessionSupervision(SessionSupervisionEvent {
                incident_id: b"incident_id".to_vec(),
                recovery_generation: 1029,
                phase: b"phase".to_vec(),
                subject: b"subject".to_vec(),
                cause: b"cause".to_vec(),
                evidence_kind: b"evidence_kind".to_vec(),
                previous_epoch: 1030,
                current_epoch: 1031,
                desired_progress: b"desired_progress".to_vec(),
                observed_execution: b"observed_execution".to_vec(),
                presentation_key: b"presentation_key".to_vec(),
                severity: b"severity".to_vec(),
                timestamp: 1032,
            }),
        ),
        (
            "BudgetConstraintExpired",
            SessionEvent::BudgetConstraintExpired(SessionBudgetConstraintExpiredEvent {
                scope: b"scope".to_vec(),
                window: b"window".to_vec(),
                unit: b"unit".to_vec(),
                timestamp: 1033,
            }),
        ),
        (
            "ProxyOverloadHold",
            SessionEvent::ProxyOverloadHold(SessionProxyOverloadHoldEvent {
                sequence_id: b"sequence_id".to_vec(),
                phase: b"phase".to_vec(),
                outcome: b"outcome".to_vec(),
                transport: b"transport".to_vec(),
                attempts: 1025,
                waited_ms: 1026,
                retry_after_secs: 1027,
                handoffs: 1028,
                held_ms: 1029,
                timestamp: 1030,
            }),
        ),
        (
            "OverloadResume",
            SessionEvent::OverloadResume(SessionOverloadResumeEvent {
                episode_id: b"episode_id".to_vec(),
                state: b"state".to_vec(),
                reason: b"reason".to_vec(),
                sequence_id: b"sequence_id".to_vec(),
                handoffs: 1031,
                held_ms: 1032,
                timestamp: 1033,
                attempt: 1034,
                probe: b"probe".to_vec(),
                prompted: true,
                attempts: 1035,
            }),
        ),
        (
            "IdentifierSpans",
            SessionEvent::IdentifierSpans(crate::link_map::SessionIdentifierSpansEvent {
                source: 166,
                spans: vec![crate::link_map::IdentifierSpan {
                    kind: 1,
                    start: 1019,
                    end: 1020,
                    id_kind: b"commit".to_vec(),
                    targets: vec![crate::link_map::IdentifierTarget {
                        key: b"commit:key".to_vec(),
                        path: b"path".to_vec(),
                        exists: true,
                        is_dir: true,
                        modified_in_session: true,
                        line: 1021,
                        col: 1022,
                        id: b"id".to_vec(),
                        commit: b"commit".to_vec(),
                        repo: b"repo".to_vec(),
                        session_id: b"session".to_vec(),
                        handle: b"handle".to_vec(),
                        short_id: b"short".to_vec(),
                        url: b"url".to_vec(),
                    }],
                }],
                timestamp: 1023,
                line_text: b"line".to_vec(),
                event_timestamp: 1024,
                retracted: vec![b"file:retracted".to_vec()],
            }),
        ),
    ]
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex length");
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

/// The golden lines, by variant name, in file order.
fn golden() -> Vec<(String, Vec<u8>)> {
    let text = std::fs::read_to_string(golden_path()).expect("read the golden fixture");
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (name, hex) = line.split_once(' ').expect("`<variant> <hex>`");
            (name.to_string(), from_hex(hex.trim()))
        })
        .collect()
}

fn selector(event: &SessionEvent) -> u8 {
    event.as_ssz_bytes()[0]
}

#[test]
fn every_variant_has_a_sample() {
    let samples = samples();
    let mut selectors: Vec<u8> = samples.iter().map(|(_, event)| selector(event)).collect();
    selectors.sort_unstable();
    let expected: Vec<u8> = (0..u8::try_from(samples.len()).expect("fits")).collect();
    assert_eq!(
        selectors, expected,
        "one sample per union selector, none twice"
    );
    // The selector after the last sample's names no variant, so a variant
    // without a sample cannot hide at the end of the union.
    let past_the_end = [u8::try_from(samples.len()).expect("fits")];
    assert!(
        matches!(
            SessionEvent::from_ssz_bytes(&past_the_end),
            Err(ssz::DecodeError::UnionSelectorInvalid(_))
        ),
        "a variant past the samples has no sample: add one to `samples()`"
    );
}

#[test]
fn the_pinned_builds_bytes_decode_to_the_samples() {
    let samples: BTreeMap<_, _> = samples().into_iter().collect();
    for (name, bytes) in golden() {
        let sample = samples
            .get(name.as_str())
            .unwrap_or_else(|| panic!("{name}: the golden names a variant this build lacks"));
        let decoded = SessionEvent::from_ssz_bytes(&bytes).unwrap_or_else(|error| {
            panic!("{name}: the pinned build's bytes do not decode: {error:?}")
        });
        assert_eq!(&decoded, sample, "{name}: decodes to another value");
    }
}

#[test]
fn this_build_writes_the_pinned_builds_bytes() {
    let samples: BTreeMap<_, _> = samples().into_iter().collect();
    for (name, bytes) in golden() {
        let written = samples[name.as_str()].as_ssz_bytes();
        assert!(
            written == bytes,
            "{name}: this build writes {} where the pinned build wrote {}; a shipped variant \
             keeps its layout, so add a variant instead (specs/Session-Events.md § Wire \
             compatibility of the SSZ union)",
            to_hex(&written),
            to_hex(&bytes)
        );
    }
}

/// The variant names of `SessionEvent` in declaration order, read from the
/// source: the union selector of a variant is its position here. Reading the
/// source (rather than a sample) means a variant inserted in the middle is
/// caught even before anyone has written a sample for it.
///
/// rustfmt puts every variant's name at four spaces of indentation and
/// everything that continues it (the fields of a struct variant, the tuple of
/// a long one, the closing bracket) deeper or on a bracket, so a variant is a
/// line of four spaces then a capital letter, whether it is a one-line tuple,
/// a unit or spans several lines. (Doc comments and attributes start with `/`
/// and `#`.) `declared_order_agrees_with_the_samples_selectors` checks this
/// reading against the real selectors, so a shape it missed shifts every later
/// position and fails there.
fn declared_variants() -> Vec<String> {
    let source = include_str!("../src/types.rs");
    let body = source
        .split("pub enum SessionEvent {")
        .nth(1)
        .expect("the SessionEvent declaration")
        .split("\n}\n")
        .next()
        .expect("the end of the enum");
    body.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("    ")?;
            rest.chars().next().filter(char::is_ascii_uppercase)?;
            let name: String =
                rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            Some(name)
        })
        .collect()
}

/// The variants every fleet pin up to the last one cut shipped, in union
/// order (`fixtures/session_event_variant_order.txt`).
fn shipped_order() -> Vec<String> {
    include_str!("fixtures/session_event_variant_order.txt")
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| line.trim().to_string())
        .collect()
}

/// The reading of the source above agrees with the selectors this build
/// writes: for every sample, the position of its variant name in the declared
/// order is its union selector. A variant shape the reader skips would shift
/// everything after it and fail here.
#[test]
fn declared_order_agrees_with_the_samples_selectors() {
    let declared = declared_variants();
    for (name, event) in samples() {
        assert_eq!(
            declared.iter().position(|d| *d == name),
            Some(usize::from(selector(&event))),
            "{name}: its declared position is not the selector this build writes, so \
             declared_variants() misreads the enum"
        );
    }
}

/// The golden pins the bytes of the variants it has samples for, which stop at
/// the oldest pin it was cut from. A variant inserted after the last of those
/// but before one a later pin shipped moves the later one's selector without
/// touching the golden, so the order of every shipped variant is pinned in
/// `fixtures/session_event_variant_order.txt` too, and the declaration must
/// start with exactly that list.
#[test]
fn the_declaration_starts_with_the_order_every_shipped_pin_had() {
    let declared = declared_variants();
    for (selector, shipped) in shipped_order().iter().enumerate() {
        assert_eq!(
            declared.get(selector),
            Some(shipped),
            "selector {selector} was {shipped} in a shipped fleet pin and is now {}: a variant \
             was inserted before it (or removed or reordered); append new variants after {} \
             instead (specs/Session-Events.md § Wire compatibility of the SSZ union)",
            declared.get(selector).map_or("nothing", String::as_str),
            declared.last().expect("variants")
        );
    }
}

/// A variant inserted anywhere but the end of the union moves the selector of
/// every variant after it, so a peer of the previous fleet pin decodes those
/// events as the wrong variant (`specs/Session-Events.md` § Wire compatibility
/// of the SSZ union, rule 1). This compares the declaration order with the
/// selectors in the pinned build's fixture, by name, so the failure names the
/// variant that was displaced and where it now sits. Fleet pin 22's first
/// candidate failed the infra bump this way (`SpendWarning` declared before
/// `DispatcherRestarted`).
#[test]
fn no_variant_is_declared_before_a_variant_the_pinned_build_shipped() {
    let declared = declared_variants();
    for (name, bytes) in golden() {
        let pinned = usize::from(bytes[0]);
        let now = declared
            .iter()
            .position(|d| *d == name)
            .unwrap_or_else(|| panic!("{name}: shipped in the pinned build but not declared"));
        assert_eq!(
            now,
            pinned,
            "{name} has union selector {now}, the pinned build wrote {pinned}: {} now sits at \
             {pinned}, so a variant was inserted before {name} instead of being appended after {}",
            declared.get(pinned).map_or("nothing", String::as_str),
            declared.last().expect("variants")
        );
    }
}

#[test]
fn variants_the_golden_lacks_come_after_every_one_it_has() {
    let golden: Vec<String> = golden().into_iter().map(|(name, _)| name).collect();
    let samples = samples();
    let newest_pinned = samples
        .iter()
        .filter(|(name, _)| golden.iter().any(|g| g == name))
        .map(|(_, event)| selector(event))
        .max()
        .expect("the golden pins variants");
    for (name, event) in &samples {
        if !golden.iter().any(|g| g == name) {
            assert!(
                selector(event) > newest_pinned,
                "{name} is new since the pinned build, so it must be appended after every \
                 variant that build knows"
            );
        }
    }
}

/// `SessionLlmUsageEvent::first_usage_at_ms` (the spending rate's start,
/// `specs/LLM-Request-Capture.md` LRC-AREQ2) was added after the variant
/// shipped in fleet pin 48a07b0ca, so it must not change the SSZ bytes: a
/// record that knows its first-usage time writes exactly what the pinned
/// build wrote for the same record, and the pinned build's bytes read back
/// with the time unknown (0). Its JSON form carries it as an optional key.
#[test]
fn the_first_usage_time_is_json_only_and_keeps_the_pinned_layout() {
    let pinned = golden()
        .into_iter()
        .find(|(name, _)| name == "LlmUsage")
        .map(|(_, bytes)| bytes)
        .expect("the golden pins LlmUsage (fleet pin 48a07b0ca)");
    let Some((_, SessionEvent::LlmUsage(mut record))) =
        samples().into_iter().find(|(name, _)| *name == "LlmUsage")
    else {
        panic!("a LlmUsage sample");
    };
    record.first_usage_at_ms = 1004;
    let timed = SessionEvent::LlmUsage(record.clone());
    assert_eq!(
        to_hex(&timed.as_ssz_bytes()),
        to_hex(&pinned),
        "the first-usage time changed the shipped SSZ layout"
    );
    let SessionEvent::LlmUsage(decoded) =
        SessionEvent::from_ssz_bytes(&timed.as_ssz_bytes()).expect("decode")
    else {
        panic!("decodes as LlmUsage");
    };
    assert_eq!(decoded.first_usage_at_ms, 0, "SSZ does not carry it");

    let json = serde_json::to_value(&timed).expect("JSON");
    assert_eq!(json["firstUsageAtMs"], 1004);
    let back: SessionEvent = serde_json::from_value(json.clone()).expect("JSON back");
    assert_eq!(back, timed, "JSON carries it");
    // A record of a producer that predates it reads with the time unknown.
    let mut older = json;
    older.as_object_mut().expect("object").remove("firstUsageAtMs");
    let SessionEvent::LlmUsage(older) = serde_json::from_value(older).expect("older JSON") else {
        panic!("decodes as LlmUsage");
    };
    assert_eq!(older.first_usage_at_ms, 0);
}

/// A record's number and its capture session (`specs/LLM-Request-Capture.md`
/// LRC-AREQ1, "Record numbers") are keys of its JSON form only, the form of
/// the hub's stream: the shipped SSZ layout stays the pinned build's, an SSZ
/// round trip drops them, and a record without them (an older hub or proxy)
/// reads with none.
#[test]
fn the_record_number_is_json_only_and_keeps_the_pinned_layout() {
    let pinned = golden()
        .into_iter()
        .find(|(name, _)| name == "LlmUsage")
        .map(|(_, bytes)| bytes)
        .expect("the golden pins LlmUsage (fleet pin 48a07b0ca)");
    let Some((_, SessionEvent::LlmUsage(mut record))) =
        samples().into_iter().find(|(name, _)| *name == "LlmUsage")
    else {
        panic!("a LlmUsage sample");
    };
    record.number = Some(Box::new(UsageRecordNumber {
        capture_session_id: b"cs-1".to_vec(),
        seq: 7,
    }));
    let numbered = SessionEvent::LlmUsage(record);
    assert_eq!(
        to_hex(&numbered.as_ssz_bytes()),
        to_hex(&pinned),
        "the record number changed the shipped SSZ layout"
    );
    let SessionEvent::LlmUsage(decoded) =
        SessionEvent::from_ssz_bytes(&numbered.as_ssz_bytes()).expect("decode")
    else {
        panic!("decodes as LlmUsage");
    };
    assert_eq!(decoded.number, None, "SSZ does not carry them");

    let json = serde_json::to_value(&numbered).expect("JSON");
    assert_eq!(json["seq"], 7);
    assert_eq!(json["captureSessionId"], "cs-1");
    let back: SessionEvent = serde_json::from_value(json.clone()).expect("JSON back");
    assert_eq!(back, numbered, "JSON carries them");
    let mut older = json;
    let fields = older.as_object_mut().expect("object");
    fields.remove("seq");
    fields.remove("captureSessionId");
    let SessionEvent::LlmUsage(older) = serde_json::from_value(older).expect("older JSON") else {
        panic!("decodes as LlmUsage");
    };
    assert_eq!(older.number, None);
}

/// A runner's task-manager connection carries a record's first-usage time in
/// a `LlmUsageTiming` carrier sent just before it, which the connection's
/// reader folds into the record (`specs/LLM-Request-Capture.md` LRC-AREQ2
/// "Spending rate"; the frame numbering that keeps an older reader from
/// seeing it is `ah_core::task_manager_wire`'s): the record bytes stay the
/// pinned build's, the carrier is a variant the pinned build lacks, and the
/// reader of this build restores the time and passes no carrier on. A record
/// without its carrier (an older runner) passes on with the time unknown,
/// and a carrier whose record does not follow sets nothing on another
/// record. The carrier's bytes are pinned too, for the base-build check of
/// an older daemon.
#[test]
fn the_usage_timing_carrier_round_trips_over_ssz() {
    let Some((_, SessionEvent::LlmUsage(mut record))) =
        samples().into_iter().find(|(name, _)| *name == "LlmUsage")
    else {
        panic!("a LlmUsage sample");
    };
    record.first_usage_at_ms = 1004;
    let timed = SessionEvent::LlmUsage(record.clone());
    let sent = vec![timed.usage_timing_carrier().expect("a carrier"), timed];
    assert!(
        matches!(sent[0], SessionEvent::LlmUsageTiming(_)),
        "{sent:?}"
    );
    let pinned = golden()
        .into_iter()
        .find(|(name, _)| name == "LlmUsage")
        .map(|(_, bytes)| bytes)
        .expect("the pinned LlmUsage bytes");
    assert_eq!(
        sent[1].as_ssz_bytes(),
        pinned,
        "the record keeps the pinned bytes"
    );
    assert!(
        golden().iter().all(|(name, _)| name != "LlmUsageTiming"),
        "the carrier is new since the pin, so the pinned build drops it"
    );
    // What the hop's reader of this build decodes and keeps.
    let mut fold = UsageTimingFold::default();
    let received: Vec<SessionEvent> = sent
        .iter()
        .map(|event| SessionEvent::from_ssz_bytes(&event.as_ssz_bytes()).expect("decode"))
        .filter_map(|event| fold.fold(event))
        .collect();
    assert_eq!(received, vec![SessionEvent::LlmUsage(record.clone())]);
    // An older runner sends the record alone.
    let mut older = record.clone();
    older.first_usage_at_ms = 0;
    let alone = SessionEvent::from_ssz_bytes(&SessionEvent::LlmUsage(older.clone()).as_ssz_bytes())
        .expect("decode");
    assert_eq!(
        fold.fold(alone),
        Some(SessionEvent::LlmUsage(older.clone()))
    );
    // A carrier for another request sets nothing.
    let mut other = record.clone();
    other.request_id = b"another".to_vec();
    let stray = SessionEvent::LlmUsage(other).usage_timing_carrier().expect("a carrier");
    assert_eq!(fold.fold(stray), None);
    assert_eq!(
        fold.fold(SessionEvent::LlmUsage(older.clone())),
        Some(SessionEvent::LlmUsage(older))
    );
    // A record without a time, or without a request id, goes alone.
    let mut untimed = record.clone();
    untimed.first_usage_at_ms = 0;
    assert_eq!(SessionEvent::LlmUsage(untimed).usage_timing_carrier(), None);
    let mut anonymous = record;
    anonymous.request_id.clear();
    assert_eq!(
        SessionEvent::LlmUsage(anonymous).usage_timing_carrier(),
        None
    );
}

/// The JSON wire form of the two hand-over events, as agreed with the inbox
/// fold that reads them (2026-12-04; `specs/REST-Service/API.md` § Inbox, the
/// `interactive_command` item; `specs/Inbox-Prioritization.md` § Inbox
/// Items): the field names, `lastOutput` an array of strings, `pty` the
/// command's PTY stream path, `exitStatus` present only when known, and the
/// timestamp in milliseconds under `ts`.
#[test]
fn the_hand_over_events_have_the_agreed_json_form() {
    let lines = vec!["[sudo] password for dev:".to_string(), "".to_string()];
    let over = SessionEvent::command_handed_to_person(
        "sess-1",
        HandedOverCommandFields {
            id: "cmd-7",
            command_line: "sudo apt upgrade",
            classification: "interactive",
            reason: "needs the sudo password",
            last_output: &lines,
        },
        1_764_800_000_123,
    );
    assert_eq!(
        serde_json::to_value(&over).expect("JSON"),
        serde_json::json!({
            "type": "command_handed_to_person",
            "command": {
                "id": "cmd-7",
                "commandLine": "sudo apt upgrade",
                "classification": "interactive",
                "reason": "needs the sudo password",
                "lastOutput": ["[sudo] password for dev:", ""],
                "pty": "/api/v1/sessions/sess-1/commands/cmd-7/pty"
            },
            "ts": 1_764_800_000_123_u64
        })
    );
    assert_eq!(over.timestamp(), 1_764_800_000_123);
    // An id with a character a path segment cannot hold is encoded, so the
    // path still names one session and one command.
    assert_eq!(
        command_pty_path("a/b c", "cmd-1"),
        "/api/v1/sessions/a%2Fb%20c/commands/cmd-1/pty"
    );

    let exited = SessionEvent::command_returned(
        "cmd-7",
        CommandReturnOutcome::Exited,
        Some(0),
        &["done".to_string()],
        1_764_800_005_000,
    );
    assert_eq!(
        serde_json::to_value(&exited).expect("JSON"),
        serde_json::json!({
            "type": "command_returned",
            "commandId": "cmd-7",
            "outcome": "exited",
            "exitStatus": 0,
            "lastOutput": ["done"],
            "ts": 1_764_800_005_000_u64
        })
    );
    // A Windows status read as signed is the unsigned value Windows reports.
    let crashed = SessionEvent::command_returned(
        "cmd-7",
        CommandReturnOutcome::Exited,
        Some(-1_073_741_819),
        &[],
        1,
    );
    assert_eq!(
        serde_json::to_value(&crashed).expect("JSON")["exitStatus"],
        0xC000_0005_u32
    );
    for (outcome, wire) in [
        (CommandReturnOutcome::HandedBack, "handed_back"),
        (CommandReturnOutcome::Killed, "killed"),
    ] {
        // Only an exit has an exit status.
        let returned = SessionEvent::command_returned("cmd-7", outcome, Some(9), &[], 2);
        let json = serde_json::to_value(&returned).expect("JSON");
        assert_eq!(json["outcome"], wire);
        assert!(json.get("exitStatus").is_none(), "{json}");
        assert_eq!(json["lastOutput"], serde_json::json!([]));
        let back: SessionEvent = serde_json::from_value(json).expect("JSON back");
        assert_eq!(back, returned);
    }
    for event in [over, exited] {
        let back: SessionEvent =
            serde_json::from_value(serde_json::to_value(&event).expect("JSON")).expect("JSON back");
        assert_eq!(back, event);
        let (kind, _) = durable_session_event(&event).expect("durable form");
        assert!(
            kind == "command_handed_to_person" || kind == "command_returned",
            "{kind}"
        );
    }
}

/// Appends the variants the golden lacks, under the header named by
/// `AH_SESSION_EVENT_GOLDEN_APPEND`. A no-op without it.
#[test]
fn append_new_variants_when_asked() {
    let Ok(header) = std::env::var(GOLDEN_APPEND_ENV) else {
        return;
    };
    let golden: Vec<String> = golden().into_iter().map(|(name, _)| name).collect();
    let mut missing: Vec<(&str, SessionEvent)> = samples()
        .into_iter()
        .filter(|(name, _)| !golden.iter().any(|g| g == name))
        .collect();
    if missing.is_empty() {
        return;
    }
    missing.sort_by_key(|(_, event)| selector(event));
    let mut text = std::fs::read_to_string(golden_path()).expect("read the golden fixture");
    text.push_str(&format!("# {header}\n"));
    for (name, event) in missing {
        text.push_str(&format!("{name} {}\n", to_hex(&event.as_ssz_bytes())));
    }
    std::fs::write(golden_path(), text).expect("write the golden fixture");
}

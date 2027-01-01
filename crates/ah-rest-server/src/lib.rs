// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor REST API server
//!
//! This crate implements the REST API server for agent-harbor as specified in
//! the REST-Service specification. It provides endpoints for task creation,
//! session management, real-time event streaming, and capability discovery.

pub use ah_extensions;

pub mod account_limits;
pub mod account_limits_facts;
pub mod account_switch_asks;
pub mod acp;
pub mod acp_bridge;
pub mod acp_bridge_terminals;
pub mod active_session;
pub mod admission;
pub mod allocator;
pub mod completion_criteria;
mod spawn_audit;
// SC32 — additive RunningAgent adapter for AcpAgentHandle. Existing
// callers of AcpAgentHandle keep working; new callers can pick up the
// trait-based surface.
pub mod acp_bridge_running_agent;
pub mod acp_client;
pub mod agentharborfs_snapshots;
pub mod ahr_events;
pub mod append_timing;
pub mod approval_surface_hosts;
pub mod areq_ledger;
pub mod ask_service;
pub mod auth;
pub mod auto_snapshot;
pub mod background_pace;
pub mod badge_forge_webhook;
pub mod badge_periodic_merge;
pub mod binding_ledger;
pub mod blocking_question_bridge;
pub mod bootstrap_token;
pub mod bot_supervisor;
pub mod boundary_prompts;
pub mod branch_git;
pub mod branch_maintenance_catalog;
pub mod branch_maintenance_command_builder;
pub mod branch_resource_intent;
pub mod branch_resume;
pub mod browser_handoffs;
pub mod browser_hosts;
pub mod browser_network;
pub mod budget;
pub mod budget_approval;
pub mod budget_pause;
pub mod budget_release;
pub mod cache_warmth;
pub mod call_records;
pub(crate) mod campaign_telemetry;
pub mod captcha_ledger;
pub mod changes_source;
pub mod channel_inbound;
pub mod chat_install_state;
pub mod chat_rbac;
pub mod cloud_capture;
pub mod cloud_vm_image_launcher;
pub(crate) mod coalesce;
pub mod coding_history;
pub mod compute_orders;
pub mod config;
pub mod connected_servers;
pub mod context_asks;
pub mod contract_preparation;
pub mod conversation_dispatch;
pub mod conversation_export;
pub mod credentials_provider;
pub mod cross_agent_directory;
pub mod cross_agent_human;
pub mod daemon_channel;
/// SDS5: daemon authentication for data endpoints and session capability tokens.
pub mod data_access;
pub mod data_auth;
pub mod deferred_capability;
pub mod dependencies;
pub mod devcontainer_image_launcher;
pub mod direct_sessions;
pub mod domain_approvals;
pub mod durable_session_inspection;
pub mod editor_retarget;
pub mod email_agent_threads;
pub mod email_correspondence;
pub mod email_first_message;
pub mod email_inbound;
pub(crate) mod ended_cards;
pub mod endpoint_brokers;
pub mod enrollment;
pub mod error;
pub mod evaluation_scheduler;
pub mod executor;
pub mod executor_presence;
pub mod executor_routing;
pub mod extensions_consume;
pub mod extensions_entitlement;
pub mod feedback_channels;
pub mod feedback_relay;
pub mod fleet_assignment;
pub mod fleet_balance;
pub mod fleet_feed;
pub mod fleet_lifecycle_relay;
pub mod fleet_remedies;
pub mod fleet_upstream;
pub mod gate_decisions;
pub mod gateway_event_ingest;
pub mod git_invocation;
pub mod github_inbound;
pub mod gitlab_inbound;
pub mod grantee_resolver;
pub mod group_attention;
pub mod handlers;
pub mod handoff_hosts;
pub mod handoff_view_proxy;
pub mod history_sync;
pub mod host_guard;
pub mod hosted_placement;
pub mod hosted_share_backends;
pub mod hosted_task_state_sync;
pub mod hosted_workspace;
pub mod inbound_email;
pub mod inbound_messages;
pub mod inbox;
pub mod inbox_claims;
pub mod inbox_cursors;
pub mod inbox_upkeep;
pub mod ingest_facts;
pub mod irc_inbound;
/// Stops and cancels that reach a session while its launch is in progress.
pub mod json_body_guard;
pub mod launch_fence;
pub mod linear_inbound;
pub mod local_vm_image_launcher;
pub mod login_rotation;
pub mod manager_acp_host;
pub mod manager_acp_launch;
pub mod manager_acp_recorder;
pub mod manager_channel_handler;
pub mod manager_consent;
pub mod manager_conversation_reply;
pub mod manager_conversation_stream;
pub mod manager_conversation_summary;
pub mod manager_conversations;
pub mod manager_event_forks;
pub mod manager_fresh_spawn;
pub mod manager_proxy_fed;
pub mod manager_session;
pub mod manager_turn_router;
pub mod matrix_inbound;
pub mod middleware;
pub mod milestone_parser;
pub mod mock_account_limits;
pub mod mock_control;
pub mod mock_control_store;
pub mod mock_dependencies;
pub mod mock_fleet;
pub mod mock_spend_ledger;
pub mod models;
pub mod named_starting_point_maintenance;
pub mod named_starting_point_sessions;
pub mod notification_reach;
pub mod notification_routes;
pub mod oauth_token_crypto;
pub mod operation_effects;
pub mod operation_execution;
pub mod operation_registry;
#[cfg(test)]
mod operation_sandbox_refusal_tests;
pub mod session_otel;
/// WA3b — the operations a session subset is composed of, through `ah`.
pub mod subset_operations;
pub(crate) mod unknown_sessions;
/// The outbound address policy, moved to `ah-outbound-address` so the
/// repository state fetcher shares it; re-exported under its old path.
pub use ah_outbound_address as outbound_address;
/// RA-M1a (Auto-Daemonization R1): when each session's runner last repeated
/// its unchanged safe-checkpoint report, held in memory instead of recorded.
pub mod checkpoint_liveness;
pub mod extension_install;
/// An Extension's setup plan: applying and reverting its operations (VA-I4).
pub mod extension_setup;
pub mod output_schema;
pub mod payment_methods;
pub mod perf;
pub mod person_credential;
pub mod person_passkey;
pub mod placement;
pub mod plugin_core_services;
pub mod plugin_forge_github;
pub mod plugin_frame_relay;
pub mod plugin_frames;
pub mod plugin_host_supervisor;
pub mod plugin_intent_grants;
pub mod plugin_intents;
pub mod plugin_repositories;
pub mod plugin_sessions;
pub mod plugin_tenancy;
pub mod plugin_webhook;
pub mod practice_resources;
pub mod proposal_store;
pub mod proxy_usage;
pub mod pty_stream;
pub mod quic_recording_ingest;
/// RAR5: wakes sessions parked until their account's rate-limit reset.
pub mod rate_limit_wake;
/// The organization roles that only read, and the one check that says so.
pub mod read_only_roles;
pub mod recent_recordings;
/// Live-Upgrades OD-5: the sessions a restarted daemon has not heard from yet.
pub mod reconnect_window;
pub mod recording_summaries;
pub mod recording_upload_auth;
pub mod registry_credentials_provider;
pub mod replica_forward;
pub mod report_outcomes;
pub mod repository_fetcher;
pub mod request_activity;
pub(crate) mod responsibility_feed;
pub mod resume_machinery;
pub mod review_record;
pub mod roster;
pub mod safety_fallback;
pub mod sandbox_defaults;
pub mod sandbox_jobs;
pub mod scheduled_launch;
pub mod scheduled_task_system_handlers;
pub mod screen_archive;
pub mod sdk_auth;
pub mod security_audit;
pub mod server;
pub mod server_places;
pub mod service_activator;
pub mod service_credential_status;
pub mod services;
pub mod session_connector_record;
pub mod session_credentials;
pub mod session_deletion;
pub mod session_delivery;
pub(crate) mod session_event_cache;
pub mod session_git;
pub mod session_handles;
pub mod session_index;
pub mod session_lifecycle;
pub mod session_lifecycle_persist;
pub mod session_list_cursor;
pub mod session_list_filters;
pub mod session_presence;
pub(crate) mod session_prompt;
pub mod session_queue;
mod session_sandbox_over_acp;
pub mod session_sender;
pub mod session_snapshot_intents;
pub(crate) mod session_status_mirror;
pub mod share_metering;
pub mod shield_refusal;
pub mod side_effects;
pub mod slack_inbound;
pub(crate) mod spend_admission;
pub(crate) mod spend_dispatch;
pub mod starting_point_image_launcher;
pub mod startup_reconciliation;
pub mod state;
pub mod sub_session_workspace;
pub mod sudo_approvals;
pub mod sudo_authority;
pub mod supervised_launch;
/// Session-Leadership-Migration M1 — server-side `switch-os` handoff
/// orchestration: confirm-after-flush, Dormant transition, target-executor
/// provisioning via the durable-lease + orchestrator path, source-lease
/// retirement, and the leadership-migration event.
pub mod switch_os;
/// Session-Leadership-Migration M2 — content-addressed working-tree
/// materialization on the target executor and session continuation.
pub mod switch_os_materialize;
/// Session-Leadership-Migration — the deployment-supplied boundaries that make
/// `switch-os` reachable over REST (see [`handlers::switch_os`]).
pub mod switch_os_wiring;
/// Per-task configuration resolution: one resolver of a task's
/// configuration, shared by the executor and the launcher it starts.
pub mod task_config;
/// Task-Orchestration-SDK M16 — the plan as a durable graph the server
/// schedules, rather than a call stack in a Manager process that a restart
/// loses.
pub mod task_graph;
/// The limits a task puts on its sessions, and the one check every way of
/// starting work in a task passes.
mod task_limits;
/// Graph-Workflows GW1 — durable operations keyed by stable caller keys,
/// shared by program mode and graph execution.
pub mod task_operations;
pub mod task_socket;
/// Public telemetry badges (badge M2): materializing a user's badge rollup
/// per 5-minute bucket over the per-user deduplicated ledger, its default-off
/// gate, and the settings save that invalidates it.
pub mod telemetry_badge_svg;
pub mod telemetry_badges;
pub mod terminal_logs;
/// The screen snapshot an attaching terminal follower is painted from.
pub mod terminal_snapshot;
pub mod terminal_viewers;
/// Test-only: which unit tests may change the process environment
/// (`serial(env)`) and which run beside each other (`parallel(env)`).
#[cfg(test)]
mod test_env;
/// Test-support: a real bound server plus a stand-in task controller.
/// See [`test_harness`] for why this is in the crate rather than `tests/`.
#[cfg(feature = "test-support")]
pub mod test_harness;
pub(crate) mod third_party_extensions;
pub mod tls_internal;
pub mod tls_serve;
pub mod tray_metrics;
pub mod upgrade_marks;
pub mod usage_summary;
pub mod vcs_activity_consumer;
/// LR3 — pluggable hook for the `POST /api/v1/vm-sessions/launch`
/// handler. The handler co-locates the bootstrap-JWT mint + presence
/// poll inside the server process; the launcher trait owns the
/// boot step (which needs `ah-vm` + `ah-cloud-bootstrap`, both CLI-side
/// dependencies).
pub mod vm_session_launcher;
/// Voice endpoint pairing and the endpoint registry (VA-I1).
pub mod voice_endpoints;
pub mod voice_engine;
pub mod voice_inbox_mode;
pub mod voice_notes;
pub mod voice_rings;
pub mod voice_segments;
pub mod voice_spotter;
pub mod voice_surfaces;
pub(crate) mod wait_facts_watch;
pub mod wait_state;
pub mod watch;
pub mod webui_assets;
/// The WebUI passkey of the OSS single-user hub (Self-Hosted-Fleet §3.9, step 2b):
/// the sign-in mode, the relying party, the passkey store and the ceremony checks.
pub mod webui_passkey;
/// The WebUI password of the OSS single-user hub (Self-Hosted-Fleet §3.9, step 2a):
/// the hash store, the sign-in endpoint and its throttle.
pub mod webui_password;
pub mod webui_session;
pub mod whatsapp_inbound;
/// Graph-Workflows GW3 — the server's validation of workflow-graph
/// definitions: the contract crate's validator with this server's JSON Schema
/// compiler, contract and limits.
pub mod workflow_graph;
pub mod workflow_run;
/// The Workspace-Template spend circuit breaker measured at dispatch
/// (`specs/Spend-Circuit-Breakers.md` §"Workspace-Template Circuit Breaker").
pub(crate) mod workspace_breaker;
/// The approval of a tripped workspace circuit breaker's window (Spend
/// Circuit-Breakers M7 part 2).
pub(crate) mod workspace_breaker_approval;
/// The escalation page of a tripped workspace circuit breaker (Spend
/// Circuit-Breakers M7).
pub mod workspace_breaker_escalation;
/// WA1 — workspace catalog events (a workspace deleted from the catalog).
pub mod workspace_events;
pub mod workspace_feed;
pub mod workspace_feed_sweep;
mod workspace_files;
pub mod workspace_index;
pub mod workspace_materializers;
pub mod zulip_inbound;

pub use acp_bridge::{AcpAgentHandle, AcpAgentSpawnConfig, AcpBridge};
pub use acp_client::{
    BlockingAnswer, BlockingQuestion, BlockingQuestionPark, ParsedOption, ParsedQuestion,
    ParsedRequestUserInput, RestAcpClient, RestAcpClientConfig, SessionNotificationHandler,
    parse_request_user_input, request_user_input_tool_result,
};
pub use blocking_question_bridge::{
    BlockingQuestionAgent, BlockingQuestionReleaseController, ParkedQuestion,
    ParkedQuestionRegistry,
};
pub use config::{DeploymentMode, ServerConfig};
pub use dependencies::{
    build_initial_channel_router_from_store, build_tenant_channel_router_from_store,
};
pub use error::{ServerError, ServerResult};
pub use middleware::TenantMiddlewareConfig;
pub use security_audit::SecurityAuditLogger;
pub use server::{BadgeOrgInclusionsReader, BoundServer, PORT_ANNOUNCEMENT_PREFIX, Server};

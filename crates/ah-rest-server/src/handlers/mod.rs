// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request handlers

pub mod account_limits;
pub mod account_picker;
pub mod agentharborfs;
pub mod analytics;
pub mod api_key_session;
pub mod bindings;
pub mod branches;
pub mod breakage_reports;
pub mod capabilities;
pub mod chat_history;
mod chat_install_access;
pub mod chat_install_placement;
pub mod chat_onboarding;
pub mod chat_projects;
pub mod chat_rbac;
pub mod chat_rooms;
#[cfg(feature = "test-mocks")]
pub mod chat_test;
pub mod chat_tools;
pub mod chat_webhook;
pub mod config_reload;
pub mod context_files;
pub mod history;
pub mod screen_activity;
// Credential-Automation M12: the local credentials REST API (health/metadata,
// never plaintext; Refresh-now via M2+M5).
pub mod approval_surfaces;
pub mod approvals;
pub mod credentials;
pub mod delegated_agent_drafts;
pub mod delegated_agent_inbound;
pub mod delegated_agent_quotas;
pub mod delegated_agent_sessions;
pub mod delegated_agents;
pub mod delta;
pub mod direct_sessions;
pub mod drafts;
pub mod editor_support;
pub mod email_oauth;
pub mod email_outbound;
pub mod email_relay;
pub mod email_threads;
pub mod execution_profiles;
pub mod executor_enrollment;
pub mod executor_features;
pub mod executors;
pub mod extras;
pub mod extras_defaults;
pub mod feedback;
pub mod file_content;
pub mod fleet_servers;
pub mod fleet_sessions;
pub mod github_oauth;
pub mod gitlab_oauth;
pub mod health;
pub mod hosted_platform;
pub mod inbound_email;
pub mod inbox;
pub mod irc_oauth;
pub mod linear_oauth;
pub mod login;
pub mod login_mailboxes;
pub mod manager_agent;
pub mod manager_channels;
pub mod manager_thinking;
pub mod matrix_oauth;
pub mod messages;
pub mod metrics;
pub mod milestones;
pub mod novnc_proxy;
pub mod onboard;
pub mod openapi;
pub mod platform;
pub mod projects;
pub mod proposals;
pub mod recording;
pub mod recording_rpc;
pub mod remote_view;
pub mod repositories;
pub mod session_capabilities;
pub mod session_continuation;
pub mod session_import;
pub mod session_lifecycle;
pub mod session_llm_traffic;
pub mod session_search;
// SC32 — RemoteRunningAgent REST endpoints (input/model/permissions).
// `/sessions/{id}/stop` already exists; this module only adds the new ones.
pub mod domain_approvals;
pub mod endpoint_approvals;
pub mod llm_proxy;
pub mod operations;
pub mod running_agent;
pub mod sandbox_jobs;
pub mod scheduled_tasks;
pub mod sdk;
pub mod semantic_search;
pub mod sessions;
pub mod sharing;
pub mod slack_oauth;
pub mod snapshots;
pub mod starting_points;
pub mod sudo_approvals;
pub mod suggestions;
/// Session-Leadership-Migration — `POST /api/v1/sessions/{id}/switch-os`,
/// the REST surface of `ah agent command switch-os`.
pub mod switch_os;
pub mod tasks;
pub mod telegram_branded;
pub mod telemetry_otel;
pub mod user;
pub mod vault_enrollments;
pub mod vault_objects;
pub mod vm_sessions;
pub mod voice;
pub mod whatsapp_oauth;
/// Graph-Workflows GW4 — durable workflow-graph runs: admission, the
/// controller's committed steps and the progress driver's run pass.
pub mod workflow_runs;
pub mod workspace_org_chart;
pub mod workspace_template_apply;
pub mod workspace_templates;
pub mod workspaces;
pub mod zulip_oauth;

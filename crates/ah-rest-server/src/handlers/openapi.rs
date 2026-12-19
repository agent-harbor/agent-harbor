// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenAPI specification and Swagger UI endpoints

use crate::ServerResult;
use axum::response::{Html, Json};
// The json! macro is used in #[schema(example = ...)] attributes below,
// but the compiler doesn't recognize attribute macro usage.
#[allow(unused_imports)]
use serde_json::json;
use utoipa::OpenApi;

/// Main OpenAPI specification for Agent Harbor REST API
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Agent Harbor REST API",
        version = "0.1.0",
        description = "REST API for Agent Harbor - AI-powered coding sessions and task orchestration\n\n\
            ## Authentication\n\n\
            Agent Harbor supports two deployment modes with different authentication requirements:\n\n\
            ### Single-User Mode (SQLite)\n\n\
            - **No authentication required** for the default tenant\n\
            - All requests automatically use the default tenant (00000000-0000-0000-0000-000000000000)\n\
            - Suitable for local development and personal use\n\
            - Unauthenticated access is strictly limited to the default tenant\n\n\
            ### Multi-Tenant Mode (PostgreSQL)\n\n\
            - **JWT authentication required** for all tenant-scoped endpoints\n\
            - Tenant ID is extracted from the `org_id` claim in the JWT token\n\
            - Requests without valid JWT receive `401 Unauthorized`\n\
            - Requests with JWT but missing `org_id` claim receive `403 Forbidden`\n\n\
            #### JWT Token Requirements\n\n\
            When operating in multi-tenant mode, JWT tokens must:\n\n\
            - Use HS256 algorithm (tokens with `alg: none` are rejected)\n\
            - Include a valid `exp` (expiration) claim\n\
            - Include a `org_id` claim with a valid UUID\n\
            - Be provided in the `Authorization` header as: `Bearer <token>`\n\n\
            #### JWT Claims\n\n\
            - `sub`: Subject (user ID) - required\n\
            - `exp`: Expiration time (Unix timestamp) - required\n\
            - `org_id`: Tenant identifier (UUID string) - required in multi-tenant mode\n\
            - `iss`: Issuer - optional, validated if configured\n\
            - `aud`: Audience - optional, validated if configured\n\
            - `project_id`: Optional project scope within the tenant\n\
            - `roles`: User roles for authorization (array of strings)\n\n\
            ## Error Responses\n\n\
            The API uses standard HTTP status codes and returns detailed error information:\n\n\
            - `400 Bad Request`: Invalid request parameters or validation failure\n\
            - `401 Unauthorized`: Missing or invalid JWT token (multi-tenant mode)\n\
            - `403 Forbidden`: Missing org_id claim in JWT or insufficient permissions\n\
            - `404 Not Found`: Resource not found (includes cross-tenant access attempts)\n\
            - `429 Too Many Requests`: Rate limit exceeded\n\
            - `500 Internal Server Error`: Server-side error\n\n\
            Error responses follow the RFC 7807 Problem Details format.",
        contact(
            name = "Agent Harbor Team"
        ),
        license(
            name = "AGPL-3.0-only"
        )
    ),
    paths(
        crate::handlers::health::health_check,
        crate::handlers::health::readiness_check,
        crate::handlers::health::version,
        crate::handlers::health::server_status,
        crate::handlers::extensions::get_extra,
        crate::handlers::extensions::add_extra,
        crate::handlers::extensions::remove_extra,
        crate::handlers::extension_install::plan_install,
        crate::handlers::extension_install::install,
        crate::handlers::extension_install::uninstall,
        crate::handlers::extension_install::get_grants,
        crate::handlers::extension_install::set_approvals,
        crate::handlers::extension_install::revoke_grant,
        crate::handlers::extension_install::update,
        crate::handlers::extensions::publish_extra,
        crate::handlers::extensions::browse_marketplace,
        crate::handlers::extensions_defaults::get_extra_defaults,
        crate::handlers::extensions_defaults::set_extra_defaults,
        crate::handlers::config_reload::config_reload,
        crate::handlers::telemetry_otel::get_otel_status,
        crate::handlers::telemetry_otel::post_otel_test_export,
        crate::handlers::sessions::get_session_delivery,
        crate::handlers::sessions::reconcile_session_delivery,
        crate::handlers::sessions::update_session,
        crate::handlers::sessions::delete_session,
        crate::handlers::inbox::get_inbox,
        crate::handlers::inbox::post_inbox_cursor_next,
        crate::handlers::inbox::post_inbox_cursor_prev,
        crate::handlers::inbox_events::stream_inbox_events,
        crate::handlers::proposals::create_proposal,
        crate::handlers::proposals::list_proposals,
        crate::handlers::proposals::get_proposal,
        crate::handlers::proposals::approve_proposal,
        crate::handlers::proposals::reject_proposal,
        crate::handlers::inbox::claim_inbox_item,
        crate::handlers::inbox::release_inbox_item_claim,
        crate::handlers::inbox::stop_inbox_item_manager,
        crate::handlers::inbox::put_session_viewing,
        crate::handlers::manager_decision::deliver_manager_decision,
        crate::handlers::session_notifications::notify_session,
        crate::handlers::switch_os::switch_os_session,
        crate::handlers::workspaces::list_workspaces,
        crate::handlers::workspaces::get_workspace,
        crate::handlers::workspaces::create_workspace,
        crate::handlers::workspaces::enroll_workspace,
        crate::handlers::workspaces::unenroll_workspace,
        crate::handlers::workspaces::delete_workspace,
        crate::handlers::workspaces::get_workspace_configuration,
        crate::handlers::workspaces::get_workspace_org_chart,
        crate::handlers::named_starting_points::list_named_starting_points,
        crate::handlers::named_starting_points::get_named_starting_point,
        crate::handlers::named_starting_points::resolve_named_starting_point,
        crate::handlers::workspaces::apply_workspace_template,
        crate::handlers::workspace_templates::list_extensions,
        crate::handlers::connector_credentials::extension_credential_status,
        crate::handlers::workspaces::get_session_configuration,
        crate::handlers::execution_profiles::preview_execution_profile,
        crate::handlers::execution_profiles::publish_execution_profile,
        crate::handlers::execution_profiles::get_execution_profile_revision,
        crate::handlers::execution_profiles::get_task_execution_contract,
        crate::handlers::execution_profiles::get_session_execution_contract,
        crate::handlers::bindings::get_binding_budget,
        crate::handlers::bindings::put_binding_budget,
        crate::handlers::bindings::delete_binding_budget,
        crate::handlers::bindings::list_conversation_dispatches,
        crate::handlers::bindings::approve_conversation_dispatch,
        crate::handlers::bindings::reject_conversation_dispatch,
        crate::handlers::inbound_email::receive_message,
        crate::handlers::inbound_email::receive_mailgun,
        crate::handlers::inbound_email::receive_sendgrid,
        crate::handlers::inbound_email::receive_postmark,
        crate::handlers::llm_proxy::issue_device_token,
        crate::handlers::llm_proxy::issue_service_token,
        crate::handlers::llm_proxy::list_tokens,
        crate::handlers::llm_proxy::revoke_token,
        crate::handlers::llm_proxy::revoke_device,
        crate::handlers::llm_proxy::allow_device,
        crate::handlers::llm_proxy::introspect,
        crate::handlers::llm_proxy::put_registration,
        crate::handlers::llm_proxy::get_registration,
        crate::handlers::llm_proxy::post_usage,
        crate::handlers::context_breakdown::get_context_breakdown,
        crate::handlers::context_breakdown::get_context_requests,
        crate::handlers::context_breakdown::post_context_answer,
        crate::handlers::account_switch::post_account_switch,
        crate::handlers::account_switch::get_switch_requests,
        crate::handlers::account_switch::post_switch_answer,
        crate::handlers::account_limits::list_account_limits,
        crate::handlers::account_limits::get_account_limits,
        crate::handlers::account_limits::account_limits_events,
        crate::handlers::account_limits::post_account_limits_item,
        crate::handlers::account_limits::sync_account_limit_windows,
        crate::handlers::account_standings::exchange_account_standings,
        crate::handlers::cloud_sessions::list_cloud_sessions,
        crate::handlers::cloud_sessions::get_cloud_session,
        crate::handlers::cloud_sessions::exchange_cloud_sessions,
        crate::handlers::account_limits::account_limit_history,
        crate::handlers::account_limits::refresh_account_limits,
        crate::handlers::account_limits::refresh_all_account_limits,
        crate::handlers::account_picker::get_account_picker,
        crate::handlers::login_mailboxes::create_login_mailbox,
        crate::handlers::login_mailboxes::list_login_mailboxes,
        crate::handlers::login_mailboxes::get_login_mailbox,
        crate::handlers::login_mailboxes::rotate_login_mailbox,
        crate::handlers::login_mailboxes::revoke_login_mailbox,
        crate::handlers::login_mailboxes::open_pending_login,
        crate::handlers::login_mailboxes::take_pending_login,
        crate::handlers::login_mailboxes::close_pending_login,
        crate::handlers::login_mailboxes::list_login_mailbox_arrivals,
        crate::handlers::login_mailboxes::activate_login_mailbox,
        crate::handlers::session_llm_traffic::get_llm_traffic,
        crate::handlers::session_llm_traffic::get_llm_traffic_exchange,
        crate::handlers::session_llm_traffic::stream_llm_traffic,
        crate::handlers::session_llm_traffic::export_llm_traffic,
        crate::handlers::session_llm_traffic::get_llm_traffic_availability,
        crate::handlers::usage_summary::get_usage_summary,
        crate::handlers::watch::watch_session,
        crate::handlers::approvals::create_approval_request,
        crate::handlers::approvals::list_approval_requests,
        crate::handlers::approvals::get_approval_request,
        crate::handlers::approvals::decide_approval_request,
        crate::handlers::approvals::withdraw_approval_request,
        crate::handlers::approval_front_ends::decision_challenge,
        crate::handlers::approval_front_ends::enrol_front_end,
        crate::handlers::approval_front_ends::list_front_ends,
        crate::handlers::approval_front_ends::revoke_front_end,
        crate::person_passkey::registration_options,
        crate::person_passkey::registration,
        crate::person_passkey::assertion_options,
        crate::person_passkey::assertion,
        crate::handlers::approval_surfaces::get_approval_surface,
        crate::handlers::approval_surfaces::post_approval_surface_heartbeat,
        crate::handlers::approval_surfaces::post_surface_action,
        crate::handlers::approval_surfaces::verify_surface_completion,
        crate::handlers::capability_policy::get_capability_policy,
        crate::handlers::capability_policy::put_capability_policy,
        crate::handlers::capability_policy::patch_capability_policy,
        crate::handlers::capability_policy::preview_capability_policy,
        crate::handlers::capability_policy::list_policy_presets,
        crate::handlers::capability_policy::list_capabilities,
        crate::handlers::capability_policy::get_session_capability_policy,
        crate::handlers::capability_policy::list_pending_settlements,
        crate::handlers::capability_policy::settle_pending_requests,
        crate::handlers::session_capabilities::create_capability_grants,
        crate::handlers::session_capabilities::list_capability_grants,
        crate::handlers::session_capabilities::revoke_capability_grant,
        crate::handlers::compute_orders::create_compute_order,
        crate::handlers::compute_orders::get_compute_order,
    ),
    components(
        schemas(
            crate::handlers::health::HealthResponse,
            crate::handlers::health::ServerStatusResponse,
            crate::handlers::health::VersionResponse,
            crate::handlers::health::BuildInfo,
            crate::handlers::remote_view::RemoteViewStatusResponse,
            // Durable drafts (specs/Durable-Drafts.md). These are the types the
            // `drafts` tag already declared and the draft handlers already
            // accept and return, but the SERVED document registered neither
            // them nor the draft paths -- only the tag. A hosted smoke that
            // asserts the durable-draft contract against
            // `/api/v1/openapi.json` therefore read an empty set and could
            // never pass (agent-harbor/infra#599).
            //
            // `ah_rest_api_contract::ApiDoc` registers these too, but that
            // document is not the one `openapi_spec()` serves; this is.
            ah_rest_api_contract::DraftAgentConfig,
            ah_rest_api_contract::DraftCreate,
            ah_rest_api_contract::DraftDeliveryConfig,
            ah_rest_api_contract::DraftRepoConfig,
            ah_rest_api_contract::DraftRuntimeConfig,
            ah_rest_api_contract::DraftTask,
            ah_rest_api_contract::DraftUpdate,
            ah_rest_api_contract::ExtensionInfo,
            ah_rest_api_contract::ExtensionMcpServerInfo,
            ah_rest_api_contract::ExtensionCredentialInfo,
            ah_rest_api_contract::ExtensionsListResponse,
            ah_rest_api_contract::AddExtensionRequest,
            ah_rest_api_contract::ExtensionInstallPlanRequest,
            ah_rest_api_contract::ExtensionInstallPlanResponse,
            ah_rest_api_contract::ExtensionPartRequests,
            ah_rest_api_contract::ExtensionPartApproval,
            ah_rest_api_contract::ExtensionInstallRequest,
            ah_rest_api_contract::ExtensionPartState,
            ah_rest_api_contract::ExtensionInstallResponse,
            ah_rest_api_contract::ExtensionUninstallRequest,
            ah_rest_api_contract::ExtensionUninstallResponse,
            ah_rest_api_contract::SetupLeftOperation,
            ah_rest_api_contract::ExtensionPartGrant,
            ah_rest_api_contract::ExtensionGrantsResponse,
            ah_rest_api_contract::ExtensionApprovalsRequest,
            ah_rest_api_contract::ExtensionRevokeRequest,
            ah_rest_api_contract::ExtensionUpdateRequest,
            ah_rest_api_contract::ExtensionUpdateResponse,
            ah_rest_api_contract::ExtensionsMutationResponse,
            ah_rest_api_contract::MarketplaceExtensionSummary,
            ah_rest_api_contract::MarketplaceBrowseResponse,
            ah_rest_api_contract::ExtensionsWithEntry,
            ah_rest_api_contract::ExtensionOptionsScope,
            ah_rest_api_contract::ExtensionEnablementState,
            ah_rest_api_contract::ExtensionEnablementEntry,
            ah_rest_api_contract::ExtensionDefaultsResponse,
            ah_rest_api_contract::SetExtensionDefaultsRequest,
            ah_rest_api_contract::ConfigReloadRequest,
            ah_rest_api_contract::ConfigReloadCatalogEntry,
            ah_rest_api_contract::ConfigReloadDiffEntry,
            ah_rest_api_contract::ConfigReloadDiff,
            ah_rest_api_contract::ConfigReloadDisabledEntry,
            ah_rest_api_contract::ConfigReloadSubsystemEffect,
            ah_rest_api_contract::ConfigReloadResponse,
            ah_rest_api_contract::TelemetryOtelConfigured,
            ah_rest_api_contract::TelemetryOtelDroppedCount,
            ah_rest_api_contract::TelemetryOtelProcess,
            ah_rest_api_contract::TelemetryOtelTotals,
            ah_rest_api_contract::TelemetryOtelStatusResponse,
            ah_rest_api_contract::TelemetryOtelTestExportRequest,
            ah_rest_api_contract::TelemetryOtelTestExportResponse,
            ah_rest_api_contract::SessionDeliveryReconciliationOutcome,
            ah_rest_api_contract::SessionDeliveryReconciliationRequest,
            ah_rest_api_contract::SessionDeliveryReconciliationResponse,
            ah_rest_api_contract::SessionDeliveryOperationResponse,
            ah_rest_api_contract::UpdateSessionRequest,
            ah_rest_api_contract::DeleteSessionRequest,
            ah_rest_api_contract::SessionPriority,
            ah_rest_api_contract::SessionPriorityChangedEvent,
            ah_rest_api_contract::CacheWarmthState,
            ah_rest_api_contract::CacheWarmthConfidence,
            ah_rest_api_contract::CacheWarmthSource,
            ah_rest_api_contract::SessionCacheWarmth,
            ah_rest_api_contract::SessionCacheWarmthEvent,
            ah_rest_api_contract::InboxItemKind,
            ah_rest_api_contract::InboxBoostReason,
            ah_rest_api_contract::InboxBoost,
            ah_rest_api_contract::InboxSessionSummary,
            ah_rest_api_contract::InboxItem,
            ah_rest_api_contract::InboxResponse,
            ah_rest_api_contract::InboxChanged,
            ah_rest_api_contract::InboxChangeReason,
            ah_rest_api_contract::InboxResync,
            ah_rest_api_contract::InboxResyncReason,
            ah_rest_api_contract::InboxCursorMoveRequest,
            ah_rest_api_contract::InboxCursorMoveResponse,
            ah_rest_api_contract::InboxCursorPosition,
            ah_rest_api_contract::InboxCursorAhead,
            ah_rest_api_contract::InboxClaimRequest,
            ah_rest_api_contract::InboxClaim,
            ah_rest_api_contract::InboxManagerComposing,
            ah_rest_api_contract::InboxSecurityGate,
            ah_rest_api_contract::InboxSecurityApproval,
            ah_rest_api_contract::InboxAreqApproval,
            ah_rest_api_contract::InboxCallVerdict,
            ah_rest_api_contract::InboxNote,
            ah_rest_api_contract::InboxInteractiveCommand,
            ah_rest_api_contract::ManagerDispositionKind,
            ah_rest_api_contract::InboxManagerDisposition,
            ah_rest_api_contract::InboxManagerStopped,
            ah_rest_api_contract::ManagerDecisionActionKind,
            ah_rest_api_contract::ManagerDecisionAction,
            ah_rest_api_contract::ManagerDecisionDelivery,
            ah_rest_api_contract::SessionNotificationRequest,
            ah_rest_api_contract::SessionNotificationResponse,
            ah_rest_api_contract::ManagerDecisionOutcome,
            ah_rest_api_contract::ManagerDecisionDeliveryResponse,
            ah_rest_api_contract::ManagerDecisionRefusal,
            ah_rest_api_contract::InboxDegradedServer,
            ah_rest_api_contract::InboxBackfill,
            ah_rest_api_contract::CreateProposalRequest,
            ah_rest_api_contract::CreateProposalResponse,
            ah_rest_api_contract::DecideProposalRequest,
            ah_rest_api_contract::Proposal,
            ah_rest_api_contract::ProposalDecisionInfo,
            ah_rest_api_contract::ProposalEscalation,
            ah_rest_api_contract::ProposalExecution,
            ah_rest_api_contract::ProposalExecutionReceipt,
            ah_rest_api_contract::ProposalListResponse,
            ah_rest_api_contract::ProposalRoutedLevel,
            ah_rest_api_contract::ProposalRouting,
            ah_rest_api_contract::ProposalStatus,
            ah_rest_api_contract::SessionLlmTrafficEvent,
            ah_rest_api_contract::SessionLlmTrafficCapReachedEvent,
            ah_rest_api_contract::SessionProxySilenceEvent,
            ah_rest_api_contract::SessionInvestigationVerdictEvent,
            ah_domain_types::OperatingSystem,
            ah_rest_api_contract::SwitchOsRequest,
            ah_rest_api_contract::SwitchOsFence,
            ah_rest_api_contract::SwitchOsFencedFile,
            ah_rest_api_contract::SwitchOsResponse,
            ah_rest_api_contract::SwitchOsMaterialization,
            ah_rest_api_contract::LlmProxyTokenKind,
            ah_rest_api_contract::IssueDeviceTokenRequest,
            ah_rest_api_contract::IssueServiceTokenRequest,
            ah_rest_api_contract::IssuedLlmProxyToken,
            ah_rest_api_contract::LlmProxyTokenSummary,
            ah_rest_api_contract::LlmProxyTokenList,
            ah_rest_api_contract::RevokeLlmProxyDeviceRequest,
            ah_rest_api_contract::LlmProxyDeviceState,
            ah_rest_api_contract::LlmProxyIntrospectionRequest,
            ah_rest_api_contract::LlmProxyInactiveReason,
            ah_rest_api_contract::LlmProxyIntrospectionResponse,
            ah_rest_api_contract::LlmProxyNameConstraints,
            ah_rest_api_contract::LlmProxyRegistrationRequest,
            ah_rest_api_contract::LlmProxyUsageBatch,
            ah_rest_api_contract::LlmProxyUsageItem,
            ah_rest_api_contract::LlmProxyUsageAccepted,
            ah_rest_api_contract::LlmProxyContextRequest,
            ah_rest_api_contract::LlmProxyContextRequests,
            ah_rest_api_contract::LlmProxyContextError,
            ah_rest_api_contract::LlmProxyContextAnswer,
            ah_rest_api_contract::ContextBreakdown,
            ah_rest_api_contract::ContextBreakdownWindow,
            ah_rest_api_contract::ContextBreakdownTokens,
            ah_rest_api_contract::ContextBreakdownCountingMethod,
            ah_rest_api_contract::ContextBreakdownCountingReason,
            ah_rest_api_contract::ContextBreakdownCounting,
            ah_rest_api_contract::ContextBreakdownPartKind,
            ah_rest_api_contract::ContextBreakdownPart,
            ah_rest_api_contract::ContextBreakdownToolSet,
            ah_rest_api_contract::ContextBreakdownLineRange,
            ah_rest_api_contract::ContextBreakdownFile,
            ah_rest_api_contract::ContextBreakdownFilesOmitted,
            ah_rest_api_contract::ContextBreakdownOtherToolResults,
            ah_rest_api_contract::ContextBreakdownLargestItem,
            ah_rest_api_contract::ContextBreakdownCacheLifetime,
            ah_rest_api_contract::ContextBreakdownCache,
            ah_rest_api_contract::ContextBreakdownPriceBasis,
            ah_rest_api_contract::ContextBreakdownErrorCode,
            ah_rest_api_contract::ContextBodyUnavailableReason,
            ah_rest_api_contract::ContextBreakdownProblem,
            ah_rest_api_contract::LlmProxyRegistration,
            ah_rest_api_contract::AccountLimitsSort,
            ah_rest_api_contract::AccountLimitsQuery,
            ah_rest_api_contract::AccountAvailability,
            ah_rest_api_contract::AccountLimitWindow,
            ah_rest_api_contract::AccountCredentialFactor,
            ah_rest_api_contract::AccountCredentialFacts,
            ah_rest_api_contract::AccountLimitCollector,
            ah_rest_api_contract::AccountLimitRefusedRequest,
            ah_rest_api_contract::AccountLimits,
            ah_rest_api_contract::AccountLimitsList,
            ah_rest_api_contract::AccountPickerItems,
            ah_rest_api_contract::AccountPickerStrategy,
            ah_rest_api_contract::AccountPickerAccount,
            ah_rest_api_contract::AccountPickerHeadroom,
            ah_rest_api_contract::AccountPickerDisabled,
            ah_rest_api_contract::AccountPickerDisabledReason,
            ah_rest_api_contract::AccountLimitWindowUpdated,
            ah_rest_api_contract::AccountCredentialsUpdated,
            ah_rest_api_contract::AccountLimitObservationsBatch,
            ah_rest_api_contract::AccountLimitObservationUpload,
            ah_rest_api_contract::AccountLimitObservationsAck,
            ah_rest_api_contract::AccountLimitsSyncStatus,
            ah_rest_api_contract::AccountLimitsSyncWindowsQuery,
            ah_rest_api_contract::AccountLimitSyncWindow,
            ah_rest_api_contract::AccountLimitsSyncWindows,
            ah_domain_types::account_standing::AccountStandingsExchange,
            ah_domain_types::account_standing::AccountStandingRecord,
            ah_domain_types::account_standing::AccountStanding,
            ah_domain_types::account_standing::StandingState,
            ah_domain_types::account_standing::StandingSource,
            ah_domain_types::cloud_session::CloudSessionsExchange,
            ah_domain_types::cloud_session::CloudSessionRecord,
            ah_domain_types::cloud_session::CloudSessionState,
            ah_domain_types::cloud_session::CloudSessionFilter,
            ah_rest_api_contract::AccountLimitHistoryQuery,
            ah_rest_api_contract::AccountLimitHistoryRow,
            ah_rest_api_contract::AccountLimitHistory,
            ah_rest_api_contract::AccountLimitsRefreshRequest,
            ah_rest_api_contract::AccountLimitsRefreshAccepted,
            ah_rest_api_contract::AccountLimitsRefreshSkipped,
            ah_rest_api_contract::AccountLimitsRefreshRefused,
            ah_rest_api_contract::AccountLimitsRefreshStarted,
            ah_rest_api_contract::AccountLimitsRefreshFinished,
            ah_rest_api_contract::Workspace,
            ah_rest_api_contract::WorkspaceEnrollment,
            ah_rest_api_contract::WorkspaceEnrollmentState,
            ah_rest_api_contract::WorkspaceSourceRef,
            ah_rest_api_contract::CreateWorkspaceRequest,
            ah_rest_api_contract::EnrollWorkspaceRequest,
            ah_rest_api_contract::ConfigurationFragment,
            ah_rest_api_contract::WorkspaceConfiguration,
            ah_rest_api_contract::NamedStartingPoint,
            ah_rest_api_contract::NamedStartingPointList,
            ah_rest_api_contract::NamedStartingPointRefusal,
            ah_rest_api_contract::NamedStartingPointResolution,
            ah_rest_api_contract::org::WorkspaceOrgChartResponse,
            ah_rest_api_contract::org::ExtensionCatalogSource,
            ah_rest_api_contract::org::TemplateOptionNode,
            ah_rest_api_contract::org::TemplateDirectoryNode,
            ah_rest_api_contract::org::TemplateRoleNode,
            ah_rest_api_contract::org::TemplateScheduleNode,
            ah_rest_api_contract::org::TemplateTriggerNode,
            ah_rest_api_contract::org::TemplateEscalationNode,
            ah_rest_api_contract::org::WorkspaceTemplateExtension,
            ah_rest_api_contract::org::WorkspaceTemplateCatalogResponse,
            ah_rest_api_contract::connector_catalog::ConnectorWriteGatedToolNode,
            ah_rest_api_contract::connector_catalog::ConnectorPolicyNode,
            ah_rest_api_contract::connector_catalog::ConnectorAccessModeNode,
            ah_rest_api_contract::connector_catalog::ConnectorCatalogExtension,
            ah_rest_api_contract::connector_catalog::ConnectorCatalogResponse,
            ah_rest_api_contract::connector_catalog::ExtensionCategoryCatalogResponse,
            ah_rest_api_contract::connector_catalog::CredentialVaultState,
            ah_rest_api_contract::connector_catalog::DeclaredCredentialState,
            ah_rest_api_contract::connector_catalog::DeclaredCredentialRole,
            ah_rest_api_contract::connector_catalog::CredentialOAuthStatus,
            ah_rest_api_contract::connector_catalog::DeclaredCredentialStatus,
            ah_rest_api_contract::connector_catalog::ExtensionCredentialStatusResponse,
            ah_rest_api_contract::org::ApplyWorkspaceTemplateRequest,
            ah_rest_api_contract::org::ApplyWorkspaceTemplateResponse,
            ah_rest_api_contract::org::OrgRoleNode,
            ah_rest_api_contract::org::OrgPersonNode,
            ah_rest_api_contract::org::SpendEnvelopeNode,
            ah_rest_api_contract::org::EscalationChainProjection,
            ah_rest_api_contract::org::EscalationChainSource,
            ah_rest_api_contract::org::OracleHeartbeatNode,
            ah_rest_api_contract::org::OracleKind,
            ah_rest_api_contract::org::OracleLiveStatus,
            ah_rest_api_contract::org::OracleSessionStatus,
            ah_rest_api_contract::org::DepartmentScheduleHeartbeat,
            ah_rest_api_contract::org::HeartbeatKind,
            ah_rest_api_contract::org::HeartbeatLiveStatus,
            ah_rest_api_contract::org::HeartbeatRunStatus,
            ah_rest_api_contract::org::CircuitBreakerStatus,
            ah_rest_api_contract::org::CircuitBreakerStateNode,
            ah_rest_api_contract::org::BreakerWindowStatus,
            ah_rest_api_contract::org::RoleSpendNode,
            ah_rest_api_contract::org::OrgChartLiveSources,
            ah_rest_api_contract::org::OrgAutonomyMode,
            ah_rest_api_contract::SessionConfiguration,
            ah_rest_api_contract::FieldOrigin,
            ah_rest_api_contract::DiagnosticSeverity,
            ah_rest_api_contract::DiagnosticCode,
            ah_rest_api_contract::FieldDiagnostic,
            ah_rest_api_contract::ExecutionProfilePreviewRequest,
            ah_rest_api_contract::PinnedSandboxProfile,
            ah_rest_api_contract::PreviewWorkspace,
            ah_rest_api_contract::ClosureSource,
            ah_rest_api_contract::ClosureRepository,
            ah_rest_api_contract::ClosureCredential,
            ah_rest_api_contract::PreviewClosure,
            ah_rest_api_contract::PreviewExecutorRequirements,
            ah_rest_api_contract::PreviewConnections,
            ah_rest_api_contract::ExecutionProfilePreview,
            ah_rest_api_contract::PublishExecutionProfileRequest,
            ah_rest_api_contract::ExecutionProfileRevision,
            ah_rest_api_contract::BudgetUnit,
            ah_rest_api_contract::SessionStatus,
            ah_rest_api_contract::PutBindingBudgetRequest,
            ah_rest_api_contract::BindingLedger,
            ah_rest_api_contract::BindingLedgerTask,
            ah_rest_api_contract::BindingLedgerSession,
            ah_rest_api_contract::UnfinishedObligation,
            ah_rest_api_contract::ConversationDispatchState,
            ah_rest_api_contract::ConversationDispatch,
            ah_rest_api_contract::ConversationDispatchList,
            ah_rest_api_contract::CreateLoginMailboxRequest,
            ah_rest_api_contract::LoginMailboxAddressResponse,
            ah_rest_api_contract::LoginMailboxView,
            ah_rest_api_contract::PendingLoginSummary,
            ah_rest_api_contract::OpenPendingLoginRequest,
            ah_rest_api_contract::OpenPendingLoginResponse,
            ah_rest_api_contract::TakePendingLoginResponse,
            ah_rest_api_contract::LoginMailboxArrival,
            ah_rest_api_contract::ActivateLoginMailboxRequest,
            ah_rest_api_contract::PositiveProbeRecord,
            ah_rest_api_contract::NegativeProbeRecord,
            ah_rest_api_contract::ProblemDetails,
            ErrorResponse,
            UnauthorizedError,
            ForbiddenError,
        )
    ),
    modifiers(&SecurityAddon),
    servers(
        (url = "http://localhost:3001", description = "Local development server"),
        (url = "https://api.agent-harbor.dev", description = "Production server")
    ),
    tags(
        (name = "health", description = "Health check and status endpoints (no authentication required)"),
        (name = "usage-summary", description = "A session's cost, spending rate and context occupancy, computed by the server from its usage records, and the SSE stream that pushes each change; never part of the session event stream (REST-Service/API.md § Session Usage Summary)"),
        (name = "llm-traffic", description = "A session's captured LLM traffic: the exchanges, their detail, a live stream and exports (specs/LLM-Traffic-Visualizer.md)"),
        (name = "tasks", description = "Task management endpoints"),
        (name = "extras", description = "Extras management endpoints (list/info/add/remove/install/publish)"),
        (name = "telemetry", description = "OpenTelemetry export health: exporter status and the canary self-test (specs/OpenTelemetry-Observability-Export.md)"),
        (name = "sessions", description = "Session management endpoints"),
        (name = "feedback", description = "Human feedback endpoints"),
        (name = "capabilities", description = "System capabilities endpoints"),
        (name = "projects", description = "Project and repository management endpoints"),
        (name = "workspaces", description = "Workspace management endpoints"),
        (name = "proposals", description = "Write-gated connector tool proposals: hold a call, list and show proposals, approve (and run the held call once) or reject (specs/Department-SaaS-Connectors.md)"),
        (name = "drafts", description = "Draft management endpoints"),
        (name = "llm-proxy", description = "Remote LLM proxy: device tokens, device revocation, the proxy service token, token introspection and the CA fingerprint report"),
        (name = "account-limits", description = "Account limits dashboard: every account's usage-limit windows, credential expiry and availability (an SDS5 data endpoint of the account-limits source)"),
        (name = "cloud-sessions", description = "The cloud-session registry: one record per Claude Code for web session, merged by the record's one rule (specs/3rd-Party-Agents/Claude-Code-Web.md § Registry, CLD-AREQ1)"),
        (name = "login-mailboxes", description = "Owner-scoped login mailboxes: forwarded provider login mail for the caller's credential accounts"),
        (name = "approval-requests", description = "Approval requests for irreversible outward steps: raise, list, read, decide (a person holding every required category, with the person credential) and withdraw, and the prepared page (surface) a person or a covered payment completes the step on (specs/Interactive-Login-Requests.md APR-AREQ1-APR-AREQ6)"),
        (name = "person-passkeys", description = "The hosted person credential: a person registers a WebAuthn passkey and confirms, with an assertion with user verification, that it is them deciding an approval request, driving its surface or granting the payment capability (specs/Interactive-Login-Requests.md APR-AREQ6)"),
        (name = "capability-grants", description = "Capability policies and grants: what a session may do without a person deciding each step, within the ceilings a person holding the category sets (specs/Interactive-Login-Requests.md APR-AREQ4); the capability policy that gives every capability an effect (unattended, approval, denied) per workspace, its presets, registry, previews and pending settlements, and a session's effective policy, under the server capability `capability-policy.effects` (APR-AREQ7 to APR-AREQ11)"),
        (name = "compute-orders", description = "Prepared compute orders: an acquisition review's recommendation raised as an approval request carrying the order, and the order with its enrollment verification (specs/Fleet-Balance/Compute-Remedies.md section 7, FBAL-AREQ9)")
    )
)]
pub struct ApiDoc;

/// Security scheme definitions for OpenAPI spec
struct SecurityAddon;

impl utoipa::Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "bearer_jwt",
                utoipa::openapi::security::SecurityScheme::Http(
                    utoipa::openapi::security::HttpBuilder::new()
                        .scheme(utoipa::openapi::security::HttpAuthScheme::Bearer)
                        .bearer_format("JWT")
                        .description(Some(
                            "JWT Bearer authentication for multi-tenant mode.\n\n\
                            Required claims:\n\
                            - `sub`: Subject (user ID)\n\
                            - `exp`: Expiration time (Unix timestamp)\n\
                            - `org_id`: Tenant identifier (UUID)\n\n\
                            Optional claims:\n\
                            - `iss`: Issuer (validated if configured)\n\
                            - `aud`: Audience (validated if configured)\n\
                            - `project_id`: Project scope\n\
                            - `roles`: User roles array\n\n\
                            Note: In single-user mode (SQLite), authentication is not required \
                            and all requests use the default tenant.",
                        ))
                        .build(),
                ),
            );
        }
    }
}

/// Standard error response following RFC 7807 Problem Details
#[derive(serde::Serialize, utoipa::ToSchema)]
#[schema(example = json!({
    "type": "https://docs.agent-harbor.dev/errors/validation",
    "title": "Validation Error",
    "status": 400,
    "detail": "Request validation failed",
    "errors": {}
}))]
pub struct ErrorResponse {
    /// URI reference identifying the problem type
    #[serde(rename = "type")]
    pub problem_type: String,
    /// Short, human-readable summary of the problem
    pub title: String,
    /// HTTP status code
    pub status: u16,
    /// Human-readable explanation specific to this occurrence
    pub detail: String,
    /// Additional error details (field-specific validation errors, etc.)
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    pub errors: serde_json::Map<String, serde_json::Value>,
}

/// Unauthorized error response (401)
///
/// Returned when authentication is required but missing or invalid.
/// In multi-tenant mode, this indicates:
/// - Missing Authorization header
/// - Invalid JWT token format
/// - Expired JWT token
/// - Invalid JWT signature
/// - JWT with unsupported algorithm
#[derive(serde::Serialize, utoipa::ToSchema)]
#[schema(example = json!({
    "error": "unauthorized",
    "message": "Missing or invalid Authorization header. Multi-tenant mode requires Bearer JWT token."
}))]
pub struct UnauthorizedError {
    /// Error type identifier
    pub error: String,
    /// Detailed error message
    pub message: String,
}

/// Forbidden error response (403)
///
/// Returned when authentication succeeded but authorization failed.
/// In multi-tenant mode, this typically indicates:
/// - Missing org_id claim in JWT
/// - Invalid org_id format (not a valid UUID)
/// - Insufficient permissions for the requested operation
#[derive(serde::Serialize, utoipa::ToSchema)]
#[schema(example = json!({
    "error": "forbidden",
    "message": "JWT token is missing org_id claim. Multi-tenant access requires tenant binding."
}))]
pub struct ForbiddenError {
    /// Error type identifier
    pub error: String,
    /// Detailed error message
    pub message: String,
}

/// OpenAPI specification endpoint
#[utoipa::path(
    get,
    path = "/api/v1/openapi.json",
    responses(
        (status = 200, description = "OpenAPI specification", body = Object)
    )
)]
pub async fn openapi_spec() -> ServerResult<Json<utoipa::openapi::OpenApi>> {
    Ok(Json(served_openapi()))
}

/// The server's own document with the published contract's routes and
/// schemas merged in (`specs/REST-Service/API.md` § Health and Version, the
/// proposed amendment of 2026-11-30), so the served document lists every
/// route the published one does.
///
/// The document is built once, on a thread of its own with
/// [`OPENAPI_BUILD_STACK`] bytes of stack, and then cloned: utoipa's generated
/// builders for some 900 schemas nest deeply enough, in a debug build, to
/// overflow the 2 MiB stack of the thread serving a request (a test's
/// `#[tokio::test]` thread serves its own server's requests).
pub fn served_openapi() -> utoipa::openapi::OpenApi {
    static SERVED: std::sync::OnceLock<utoipa::openapi::OpenApi> = std::sync::OnceLock::new();
    SERVED.get_or_init(build_served_openapi_on_a_large_stack).clone()
}

/// The stack of the thread [`served_openapi`] builds the document on.
pub const OPENAPI_BUILD_STACK: usize = 32 * 1024 * 1024;

fn build_served_openapi_on_a_large_stack() -> utoipa::openapi::OpenApi {
    let build = || {
        let mut document = ApiDoc::openapi();
        document.merge(ah_rest_api_contract::openapi_schema());
        document
    };
    match std::thread::Builder::new()
        .name("openapi-build".to_string())
        .stack_size(OPENAPI_BUILD_STACK)
        .spawn(build)
    {
        Ok(builder) => match builder.join() {
            Ok(document) => document,
            Err(panic) => std::panic::resume_unwind(panic),
        },
        // No thread to build on: build on this one, as before.
        Err(_) => build(),
    }
}

/// Swagger UI endpoint
#[utoipa::path(
    get,
    path = "/api/docs/",
    responses(
        (status = 200, description = "Swagger UI interface", content_type = "text/html")
    )
)]
pub async fn swagger_ui() -> Html<&'static str> {
    Html(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <meta name="description" content="Agent Harbor REST API Documentation" />
    <title>Agent Harbor REST API - Swagger UI</title>
    <link rel="stylesheet" href="https://unpkg.com/swagger-ui-dist@5.7.2/swagger-ui.css" />
</head>
<body>
<div id="swagger-ui"></div>
<script src="https://unpkg.com/swagger-ui-dist@5.7.2/swagger-ui-bundle.js" crossorigin></script>
<script src="https://unpkg.com/swagger-ui-dist@5.7.2/swagger-ui-standalone-preset.js" crossorigin></script>
<script>
    window.onload = () => {
        window.ui = SwaggerUIBundle({
            url: '/api/v1/openapi.json',
            dom_id: '#swagger-ui',
            deepLinking: true,
            presets: [
                SwaggerUIBundle.presets.apis,
                SwaggerUIStandalonePreset
            ],
            plugins: [
                SwaggerUIBundle.plugins.DownloadUrl
            ],
            layout: "StandaloneLayout"
        });
    };
</script>
</body>
</html>"#,
    )
}

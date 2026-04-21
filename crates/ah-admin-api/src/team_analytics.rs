// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Team analytics API handlers.
//!
//! These endpoints define the response contracts for the admin-only Team
//! Analytics UI. The data is currently placeholder data until production
//! aggregation over sessions, messages, subscriptions, and recording indexes is
//! connected.

use crate::models::{
    TeamAnalyticsAgentModelUsage, TeamAnalyticsConversationRecording, TeamAnalyticsMember,
    TeamAnalyticsMemberRole, TeamAnalyticsPeriod, TeamAnalyticsQuery, TeamAnalyticsResponse,
    TeamAnalyticsSubscription, TeamAnalyticsSubscriptionStatus, TeamAnalyticsWorkspace,
    TeamRecordingFile, TeamRecordingMemberFolder, TeamRecordingsResponse,
};
use crate::tenants::{AdminApiError, AdminApiState};
use axum::{
    Json,
    extract::{Query, State},
};
use std::sync::Arc;
use tracing::info;

/// Get team analytics for the selected period.
#[utoipa::path(
    get,
    path = "/admin/team-analytics",
    params(TeamAnalyticsQuery),
    responses(
        (status = 200, description = "Team analytics snapshot", body = TeamAnalyticsResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn get_team_analytics(
    State(_state): State<Arc<AdminApiState>>,
    Query(query): Query<TeamAnalyticsQuery>,
) -> Result<Json<TeamAnalyticsResponse>, AdminApiError> {
    info!("Getting team analytics for period: {:?}", query.period);
    Ok(Json(sample_team_analytics(query.period)))
}

/// Get conversation recording folders grouped by member.
#[utoipa::path(
    get,
    path = "/admin/team-analytics/recordings",
    params(TeamAnalyticsQuery),
    responses(
        (status = 200, description = "Conversation recording folders", body = TeamRecordingsResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn get_team_recordings(
    State(_state): State<Arc<AdminApiState>>,
    Query(query): Query<TeamAnalyticsQuery>,
) -> Result<Json<TeamRecordingsResponse>, AdminApiError> {
    info!(
        "Getting team recording folders for period: {:?}",
        query.period
    );
    Ok(Json(sample_team_recordings(query.period)))
}

fn scale(value: u64, period: TeamAnalyticsPeriod) -> u64 {
    match period {
        TeamAnalyticsPeriod::Last24h => (value as f64 * 0.18).round() as u64,
        TeamAnalyticsPeriod::Last7d => value,
        TeamAnalyticsPeriod::Last30d => (value as f64 * 3.7).round() as u64,
        TeamAnalyticsPeriod::Last90d => (value as f64 * 9.4).round() as u64,
    }
}

fn generated_at() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn sample_team_analytics(period: TeamAnalyticsPeriod) -> TeamAnalyticsResponse {
    TeamAnalyticsResponse {
        generated_at: generated_at(),
        period,
        workspaces: vec![
            TeamAnalyticsWorkspace {
                id: "workspace-platform".to_string(),
                name: "Platform Engineering".to_string(),
                repository_count: 18,
                active_session_count: 16,
                token_count: scale(8_420_000, period),
                member_count: 4,
            },
            TeamAnalyticsWorkspace {
                id: "workspace-product".to_string(),
                name: "Product Automation".to_string(),
                repository_count: 11,
                active_session_count: 7,
                token_count: scale(3_140_000, period),
                member_count: 3,
            },
            TeamAnalyticsWorkspace {
                id: "workspace-security".to_string(),
                name: "Security Reviews".to_string(),
                repository_count: 6,
                active_session_count: 5,
                token_count: scale(1_870_000, period),
                member_count: 2,
            },
        ],
        members: vec![
            TeamAnalyticsMember {
                id: "member-ada".to_string(),
                name: "Ada Lovelace".to_string(),
                email: "ada@blocksense.network".to_string(),
                role: TeamAnalyticsMemberRole::Admin,
                workspace_ids: vec![
                    "workspace-platform".to_string(),
                    "workspace-security".to_string(),
                ],
                subscription_ids: vec!["sub-codex-pro".to_string(), "sub-claude-max".to_string()],
                token_count: scale(4_950_000, period),
                message_count: scale(1_240, period),
                lines_of_code: scale(18_420, period),
                session_count: scale(34, period),
                last_active_at: Some("2026-04-21T07:58:00Z".to_string()),
            },
            TeamAnalyticsMember {
                id: "member-grace".to_string(),
                name: "Grace Hopper".to_string(),
                email: "grace@blocksense.network".to_string(),
                role: TeamAnalyticsMemberRole::Admin,
                workspace_ids: vec!["workspace-platform".to_string()],
                subscription_ids: vec![
                    "sub-codex-plus".to_string(),
                    "sub-opencode-zen".to_string(),
                ],
                token_count: scale(3_720_000, period),
                message_count: scale(980, period),
                lines_of_code: scale(12_830, period),
                session_count: scale(28, period),
                last_active_at: Some("2026-04-21T06:40:00Z".to_string()),
            },
            TeamAnalyticsMember {
                id: "member-katherine".to_string(),
                name: "Katherine Johnson".to_string(),
                email: "katherine@blocksense.network".to_string(),
                role: TeamAnalyticsMemberRole::Developer,
                workspace_ids: vec!["workspace-product".to_string()],
                subscription_ids: vec!["sub-claude-pro".to_string()],
                token_count: scale(2_180_000, period),
                message_count: scale(620, period),
                lines_of_code: scale(9_440, period),
                session_count: scale(17, period),
                last_active_at: Some("2026-04-20T21:15:00Z".to_string()),
            },
            TeamAnalyticsMember {
                id: "member-margaret".to_string(),
                name: "Margaret Hamilton".to_string(),
                email: "margaret@blocksense.network".to_string(),
                role: TeamAnalyticsMemberRole::Developer,
                workspace_ids: vec![
                    "workspace-security".to_string(),
                    "workspace-platform".to_string(),
                ],
                subscription_ids: vec![
                    "sub-claude-max".to_string(),
                    "sub-opencode-zen".to_string(),
                ],
                token_count: scale(1_920_000, period),
                message_count: scale(510, period),
                lines_of_code: scale(7_920, period),
                session_count: scale(13, period),
                last_active_at: Some("2026-04-20T17:30:00Z".to_string()),
            },
            TeamAnalyticsMember {
                id: "member-barbara".to_string(),
                name: "Barbara Liskov".to_string(),
                email: "barbara@blocksense.network".to_string(),
                role: TeamAnalyticsMemberRole::Viewer,
                workspace_ids: vec!["workspace-product".to_string()],
                subscription_ids: vec!["sub-codex-plus".to_string()],
                token_count: scale(660_000, period),
                message_count: scale(180, period),
                lines_of_code: scale(1_260, period),
                session_count: scale(5, period),
                last_active_at: Some("2026-04-19T11:05:00Z".to_string()),
            },
        ],
        subscriptions: vec![
            TeamAnalyticsSubscription {
                id: "sub-codex-plus".to_string(),
                provider: "Codex".to_string(),
                plan_name: "Plus".to_string(),
                status: TeamAnalyticsSubscriptionStatus::Active,
                token_limit: Some(scale(5_000_000, period)),
                tokens_consumed: scale(2_440_000, period),
                renews_at: Some("2026-05-01T00:00:00Z".to_string()),
            },
            TeamAnalyticsSubscription {
                id: "sub-codex-pro".to_string(),
                provider: "Codex".to_string(),
                plan_name: "Pro".to_string(),
                status: TeamAnalyticsSubscriptionStatus::Active,
                token_limit: Some(scale(12_000_000, period)),
                tokens_consumed: scale(6_710_000, period),
                renews_at: Some("2026-05-08T00:00:00Z".to_string()),
            },
            TeamAnalyticsSubscription {
                id: "sub-claude-pro".to_string(),
                provider: "Claude".to_string(),
                plan_name: "Pro".to_string(),
                status: TeamAnalyticsSubscriptionStatus::Active,
                token_limit: Some(scale(6_000_000, period)),
                tokens_consumed: scale(3_150_000, period),
                renews_at: Some("2026-04-30T00:00:00Z".to_string()),
            },
            TeamAnalyticsSubscription {
                id: "sub-claude-max".to_string(),
                provider: "Claude".to_string(),
                plan_name: "Max".to_string(),
                status: TeamAnalyticsSubscriptionStatus::Active,
                token_limit: Some(scale(18_000_000, period)),
                tokens_consumed: scale(8_240_000, period),
                renews_at: Some("2026-05-12T00:00:00Z".to_string()),
            },
            TeamAnalyticsSubscription {
                id: "sub-opencode-zen".to_string(),
                provider: "OpenCode".to_string(),
                plan_name: "Zen".to_string(),
                status: TeamAnalyticsSubscriptionStatus::Trialing,
                token_limit: None,
                tokens_consumed: scale(1_920_000, period),
                renews_at: Some("2026-05-03T00:00:00Z".to_string()),
            },
        ],
        usage_by_agent_model: vec![
            TeamAnalyticsAgentModelUsage {
                agent_name: "Codex".to_string(),
                model_name: "gpt-5.4".to_string(),
                token_count: scale(4_600_000, period),
                session_count: scale(29, period),
                member_id: "member-ada".to_string(),
                workspace_id: "workspace-platform".to_string(),
            },
            TeamAnalyticsAgentModelUsage {
                agent_name: "Codex".to_string(),
                model_name: "gpt-5.4-mini".to_string(),
                token_count: scale(2_050_000, period),
                session_count: scale(20, period),
                member_id: "member-grace".to_string(),
                workspace_id: "workspace-product".to_string(),
            },
            TeamAnalyticsAgentModelUsage {
                agent_name: "Claude Code".to_string(),
                model_name: "Claude 3.7 Sonnet".to_string(),
                token_count: scale(3_150_000, period),
                session_count: scale(24, period),
                member_id: "member-katherine".to_string(),
                workspace_id: "workspace-product".to_string(),
            },
        ],
        recordings: sample_recordings(period),
    }
}

fn sample_recordings(period: TeamAnalyticsPeriod) -> Vec<TeamAnalyticsConversationRecording> {
    vec![
        TeamAnalyticsConversationRecording {
            id: "rec-latency".to_string(),
            member_id: "member-ada".to_string(),
            workspace_id: "workspace-platform".to_string(),
            title: "Trace executor queue latency regression".to_string(),
            agent_name: "Codex".to_string(),
            model_name: "gpt-5.4".to_string(),
            token_count: scale(840_000, period),
            started_at: "2026-04-21T07:12:00Z".to_string(),
            duration_seconds: 2880,
            s3_uri: "s3://agent-harbor-recordings/platform/2026/04/21/rec-latency".to_string(),
        },
        TeamAnalyticsConversationRecording {
            id: "rec-audit".to_string(),
            member_id: "member-margaret".to_string(),
            workspace_id: "workspace-security".to_string(),
            title: "Review denied filesystem access events".to_string(),
            agent_name: "Gemini CLI".to_string(),
            model_name: "Gemini 2.5 Pro".to_string(),
            token_count: scale(420_000, period),
            started_at: "2026-04-20T17:30:00Z".to_string(),
            duration_seconds: 1920,
            s3_uri: "s3://agent-harbor-recordings/security/2026/04/20/rec-audit".to_string(),
        },
        TeamAnalyticsConversationRecording {
            id: "rec-onboarding".to_string(),
            member_id: "member-katherine".to_string(),
            workspace_id: "workspace-product".to_string(),
            title: "Implement onboarding task templates".to_string(),
            agent_name: "Claude Code".to_string(),
            model_name: "Claude 3.7 Sonnet".to_string(),
            token_count: scale(730_000, period),
            started_at: "2026-04-20T09:45:00Z".to_string(),
            duration_seconds: 3540,
            s3_uri: "s3://agent-harbor-recordings/product/2026/04/20/rec-onboarding".to_string(),
        },
    ]
}

fn sample_team_recordings(period: TeamAnalyticsPeriod) -> TeamRecordingsResponse {
    let recordings = sample_recordings(period);

    TeamRecordingsResponse {
        generated_at: generated_at(),
        period,
        members: vec![
            TeamRecordingMemberFolder {
                member_id: "member-ada".to_string(),
                member_name: "Ada Lovelace".to_string(),
                member_email: "ada@blocksense.network".to_string(),
                role: TeamAnalyticsMemberRole::Admin,
                recording_count: 1,
                total_tokens: scale(840_000, period),
                latest_started_at: Some("2026-04-21T07:12:00Z".to_string()),
                recordings: recordings
                    .iter()
                    .filter(|recording| recording.member_id == "member-ada")
                    .map(recording_to_file)
                    .collect(),
            },
            TeamRecordingMemberFolder {
                member_id: "member-katherine".to_string(),
                member_name: "Katherine Johnson".to_string(),
                member_email: "katherine@blocksense.network".to_string(),
                role: TeamAnalyticsMemberRole::Developer,
                recording_count: 1,
                total_tokens: scale(730_000, period),
                latest_started_at: Some("2026-04-20T09:45:00Z".to_string()),
                recordings: recordings
                    .iter()
                    .filter(|recording| recording.member_id == "member-katherine")
                    .map(recording_to_file)
                    .collect(),
            },
            TeamRecordingMemberFolder {
                member_id: "member-margaret".to_string(),
                member_name: "Margaret Hamilton".to_string(),
                member_email: "margaret@blocksense.network".to_string(),
                role: TeamAnalyticsMemberRole::Developer,
                recording_count: 1,
                total_tokens: scale(420_000, period),
                latest_started_at: Some("2026-04-20T17:30:00Z".to_string()),
                recordings: recordings
                    .iter()
                    .filter(|recording| recording.member_id == "member-margaret")
                    .map(recording_to_file)
                    .collect(),
            },
        ],
    }
}

fn recording_to_file(recording: &TeamAnalyticsConversationRecording) -> TeamRecordingFile {
    let workspace_name = match recording.workspace_id.as_str() {
        "workspace-platform" => "Platform Engineering",
        "workspace-product" => "Product Automation",
        "workspace-security" => "Security Reviews",
        _ => "Unknown Workspace",
    };

    TeamRecordingFile {
        id: recording.id.clone(),
        workspace_id: recording.workspace_id.clone(),
        workspace_name: workspace_name.to_string(),
        title: recording.title.clone(),
        agent_name: recording.agent_name.clone(),
        model_name: recording.model_name.clone(),
        token_count: recording.token_count,
        started_at: recording.started_at.clone(),
        duration_seconds: recording.duration_seconds,
        s3_uri: recording.s3_uri.clone(),
    }
}

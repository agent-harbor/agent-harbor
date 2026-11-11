// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah.campaign` root span (OpenTelemetry-Observability-Export milestone
//! M5).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Architecture &
//! Distributed Trace Hierarchy" and § "Exporter Lifecycle" ("The campaign
//! span"). A campaign is the spawn DAG of one root session (a session with no
//! parent): the Manager and every sub-session it spawns through
//! `spawnSession` / `POST /api/v1/tasks/{id}/sub-sessions`. Every session of
//! the DAG already runs in the trace the root's id derives
//! ([`ah_otel::SessionTraceIds`]), and each recorder's `ah.session` span names
//! the campaign span's derived id as its parent; this module emits that
//! parent, so the trace has a root.
//!
//! - **When.** Once, when the root session ends (the executor observes its
//!   process exit, or a stop or cancel), covering the root's lifetime: from its
//!   creation to its end. A sub-session that outlives the root still belongs
//!   to the campaign's trace; OpenTelemetry allows a child to end after its
//!   parent.
//! - **Through which exporter.** The root session's own `[telemetry.otel]`
//!   table — the table its recorder and proxies export with (the session's
//!   organization and team database layers over its workspace files), never
//!   the daemon's host table: one repository's campaign must not reach the
//!   collector another repository (or the host) configured. A session whose
//!   configuration sets no table, or a disabled or refused one, emits no
//!   campaign span. One exporter per distinct table is started on first use
//!   and kept (status component `ah-server`), so a host with one table runs
//!   one campaign exporter; each campaign span is flushed, bounded, after it
//!   is queued.
//! - **What.** `ah.campaign` (`SpanKind::Internal`) with the campaign's
//!   derived context and no parent; `ah.campaign_id` (the root session id,
//!   which is also the campaign key every session's `AH_TELEMETRY_SESSION`
//!   carries), `ah.org_id`, `ah.team_id` (when the session runs under a team)
//!   and `ah.session_id` of the root; an error status when the root failed.
//!   `ah.milestone_id` is not set: the executor does not know one. It passes
//!   the mandatory scrubber like every span, with the recorder's telemetry
//!   shield (credential patterns and URL credentials; the executor holds no
//!   session secret values).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::telemetry::OtelConfig;
use ah_otel::{ContentPolicy, ExportPipeline, SpanKind, SpanRecord, TelemetryEmitter};
use ah_rest_api_contract::{Session, SessionStatus};

/// How long the executor waits, in the background, for a campaign span's
/// export before giving up on it.
const CAMPAIGN_FLUSH: Duration = Duration::from_secs(5);

/// The executor's campaign-span exporters: one per distinct session table,
/// and the campaigns already emitted (a root that is stopped and then swept
/// is emitted once).
#[derive(Default)]
pub(crate) struct CampaignTelemetry {
    pipelines: std::sync::Mutex<HashMap<String, Arc<ExportPipeline>>>,
    emitted: std::sync::Mutex<HashSet<String>>,
}

impl std::fmt::Debug for CampaignTelemetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CampaignTelemetry").finish_non_exhaustive()
    }
}

/// The `ah.campaign` span of the campaign rooted at `root` (a session with no
/// parent) in the organization `org_id` and team `team_id`.
pub(crate) fn campaign_span(root: &Session, org_id: &str, team_id: Option<&str>) -> SpanRecord {
    let ids = ah_otel::SessionTraceIds::derive(&root.id, &root.id);
    let mut span = SpanRecord::with_context("ah.campaign", SpanKind::Internal, ids.campaign, None);
    span.start_unix_nanos = unix_nanos(root.created_at);
    span.end_unix_nanos =
        unix_nanos(root.ended_at.unwrap_or_else(chrono::Utc::now)).max(span.start_unix_nanos);
    span.set_attribute("ah.campaign_id", root.id.as_str());
    span.set_attribute("ah.session_id", root.id.as_str());
    span.set_attribute("ah.org_id", org_id);
    if let Some(team) = team_id {
        span.set_attribute("ah.team_id", team);
    }
    if matches!(root.status, SessionStatus::Failed) {
        span.set_error("the campaign's root session failed");
    }
    span
}

fn unix_nanos(at: chrono::DateTime<chrono::Utc>) -> u64 {
    at.timestamp_nanos_opt().map(|nanos| nanos.max(0) as u64).unwrap_or(0)
}

impl CampaignTelemetry {
    /// Whether the campaign rooted at `root_id` still has to be emitted;
    /// marks it emitted.
    pub(crate) fn claim(&self, root_id: &str) -> bool {
        self.emitted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(root_id.into())
    }

    /// Emit `span` through the exporter of `table` (started on first use),
    /// reading credential references and the status directory from `env`,
    /// and flush it in the background. A disabled table emits nothing; a
    /// table whose exporter cannot start is logged (telemetry never stops the
    /// executor).
    pub(crate) fn emit(
        &self,
        table: &OtelConfig,
        span: SpanRecord,
        env: &dyn Fn(&str) -> Option<String>,
    ) {
        if !table.enabled {
            return;
        }
        let key = serde_json::to_string(table).unwrap_or_default();
        let pipeline = {
            let mut pipelines =
                self.pipelines.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            match pipelines.get(&key) {
                Some(pipeline) => Arc::clone(pipeline),
                None => match ah_otel::launch::start_pipeline(
                    table,
                    ah_otel::launch::component::SERVER,
                    env,
                ) {
                    Ok(Some(pipeline)) => {
                        pipelines.insert(key, Arc::clone(&pipeline));
                        pipeline
                    }
                    Ok(None) => return,
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            "cannot start the exporter for the campaign span; it is not exported"
                        );
                        return;
                    }
                },
            }
        };
        let emitter = TelemetryEmitter::new(
            Arc::clone(&pipeline),
            ah_recorder::telemetry::recorder_telemetry_shield(),
            ContentPolicy::from_config(table),
        );
        emitter.emit(span);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if !pipeline.flush(CAMPAIGN_FLUSH).await {
                    tracing::warn!("the campaign span's export did not finish in time");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    //! Mocks, and why: `ah_otel::test_support::OtlpHttpReceiver`, an
    //! in-process OTLP/HTTP collector — the assertions are on what a
    //! collector receives. The exporter, the shield and the span are real.
    use super::*;
    use ah_otel::test_support::{OtlpHttpReceiver, span_string_attribute};

    fn root_session(id: &str, status: SessionStatus) -> Session {
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "id": id,
            "task": { "prompt": "manage" },
            "agent": { "type": "claude", "version": "latest" },
            "runtime": { "type": "local" },
            "workspace": { "snapshotProvider": "git", "mountPath": "", "readOnly": false },
            "vcs": { "repoUrl": null, "branch": null, "commit": null },
            "status": "running",
            "createdAt": "2026-11-10T10:00:00Z",
            "updatedAt": "2026-11-10T10:00:00Z",
            "links": { "self": "", "events": "", "logs": "" }
        }))
        .expect("a minimal session");
        session.status = status;
        session.ended_at = Some(session.created_at + chrono::Duration::seconds(90));
        session
    }

    /// The campaign span carries the derived campaign context (the parent
    /// every `ah.session` of the DAG names), the root's lifetime and the
    /// campaign attributes; it is exported once through the session's table,
    /// and never through a disabled one.
    #[tokio::test]
    async fn the_campaign_span_is_the_derived_root_of_the_campaign_trace() {
        let receiver = OtlpHttpReceiver::start().await;
        let status = tempfile::tempdir().unwrap();
        let status_dir = status.path().to_string_lossy().into_owned();
        let env = move |name: &str| {
            (name == ah_otel::status::TELEMETRY_STATUS_DIR_ENV).then(|| status_dir.clone())
        };
        let table: OtelConfig = serde_json::from_value(serde_json::json!({
            "enabled": true, "endpoint": receiver.endpoint(), "scheduled_delay_ms": 50
        }))
        .unwrap();
        let telemetry = CampaignTelemetry::default();
        let root = root_session("01J0CAMPAIGNROOT", SessionStatus::Failed);
        assert!(telemetry.claim(&root.id));
        assert!(!telemetry.claim(&root.id), "a campaign is claimed once");
        telemetry.emit(&table, campaign_span(&root, "org-1", Some("team-1")), &env);
        let disabled = OtelConfig {
            enabled: false,
            ..table.clone()
        };
        telemetry.emit(
            &disabled,
            campaign_span(
                &root_session("other", SessionStatus::Completed),
                "org-1",
                None,
            ),
            &env,
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let span = loop {
            if let Some(span) = receiver.spans().into_iter().find(|s| s.name == "ah.campaign") {
                break span;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no campaign span arrived"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let ids = ah_otel::SessionTraceIds::derive(&root.id, "any-session-of-the-dag");
        assert_eq!(span.trace_id, ids.campaign.trace_id.to_bytes().to_vec());
        assert_eq!(span.span_id, ids.campaign.span_id.to_bytes().to_vec());
        assert!(
            span.parent_span_id.is_empty(),
            "the campaign span is the root"
        );
        assert_eq!(
            span.end_time_unix_nano - span.start_time_unix_nano,
            90_000_000_000
        );
        assert_eq!(
            span_string_attribute(&span, "ah.campaign_id"),
            Some(root.id.as_str())
        );
        assert_eq!(span_string_attribute(&span, "ah.org_id"), Some("org-1"));
        assert_eq!(span_string_attribute(&span, "ah.team_id"), Some("team-1"));
        assert_eq!(
            span.status.as_ref().map(|s| s.code),
            Some(ah_otel::proto::tonic::trace::v1::status::StatusCode::Error as i32)
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            receiver.spans().iter().filter(|s| s.name == "ah.campaign").count(),
            1,
            "the disabled table exported nothing"
        );
    }
}

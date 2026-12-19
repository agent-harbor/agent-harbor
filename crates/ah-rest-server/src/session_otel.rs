// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's own `[telemetry.otel]` table, and the exporters the server
//! starts for such tables.
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Exporter
//! Lifecycle". The server exports a session's telemetry with that session's
//! table — its task's own configuration (`specs/Configuration.md` §
//! "Per-task resolution", [`crate::task_config`]: the host files, its
//! workspace's workspace file, its repository's files and the database
//! layers its scope selects) — and never with the daemon's host table: one
//! repository's session must not reach a collector another repository, or
//! the host, configured. Two producers use it:
//!
//! - the executor's `ah.campaign` span ([`crate::campaign_telemetry`]);
//! - the session listener's telemetry ingest
//!   ([`crate::handlers::telemetry_ingest`]), which forwards what a
//!   sandboxed session's processes export through the relay.
//!
//! Each keeps one exporter per distinct table ([`SessionTableExporters`]),
//! started on first use (status component `ah-server`) and kept for the
//! server's lifetime.

use std::collections::HashMap;
use std::sync::Arc;

use ah_config_types::telemetry::OtelConfig;
use ah_local_db::Database;
use ah_otel::ExportPipeline;
use ah_rest_api_contract::Session;

/// The configuration scope of `session` (its organization, team, workspace
/// and repository), defaulting to its organization alone when the scope
/// cannot be read.
pub(crate) async fn session_scope(
    db: &Database,
    session: &Session,
) -> ah_local_db::SessionConfigScope {
    let org_id = session
        .org_id
        .clone()
        .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
    match crate::config::session_config_scope(db, &org_id, &session.id).await {
        Ok(Some(scope)) => scope,
        Ok(None) | Err(_) => ah_local_db::SessionConfigScope {
            org_id,
            team_id: None,
            workspace_uid: None,
            repo_key: None,
        },
    }
}

/// The `[telemetry.otel]` table of `session`'s own configuration — the
/// resolution its launch recorded, or one made now from its workspace and
/// `scope` ([`crate::task_config::session_task_config`]) — when one is set.
/// `Err`: the configuration cannot be resolved or the table does not
/// deserialize (the reason).
pub(crate) async fn session_otel_table(
    db: &Database,
    session: &Session,
    scope: &ah_local_db::SessionConfigScope,
) -> Result<Option<OtelConfig>, String> {
    let launch_dir = crate::executor::rest_child_socket_dir(&session.id);
    let task = crate::task_config::session_task_config(db, session, scope, &launch_dir)
        .await
        .map_err(|error| format!("{error:#}"))?;
    task_otel_table(&session.id, task).await
}

/// The `[telemetry.otel]` table of the task whose configuration inputs are
/// `task` ([`crate::task_config::resolve_task_configuration`]): every layer
/// of the task, their `enforced` pins applied, and the export settings
/// honoured only from trusted layers (M6). `Err`: the configuration cannot be
/// resolved or the table does not deserialize (the reason).
pub(crate) async fn task_otel_table(
    session_id: &str,
    task: crate::task_config::TaskConfigInputs,
) -> Result<Option<OtelConfig>, String> {
    crate::task_config::resolve_task_configuration_blocking(task, Vec::new())
        .await
        .map_err(|error| format!("{error:#}"))
        .and_then(|resolved| {
            // OpenTelemetry M6: the loader kept the repository's export
            // settings out of the table (`config_core::otel_floor`); say
            // which, per session, naming keys and never values.
            if !resolved.otel_floor.is_empty() {
                let keys: Vec<&str> =
                    resolved.otel_floor.iter().map(|floored| floored.key.as_str()).collect();
                tracing::warn!(
                    session_id = %session_id,
                    ?keys,
                    "[telemetry.otel] settings from an untrusted layer were ignored; only a \
                     trusted layer chooses where telemetry is exported and which credentials it \
                     sends"
                );
            }
            resolved
                .json
                .get("telemetry")
                .and_then(|telemetry| telemetry.get("otel"))
                .cloned()
                .map(serde_json::from_value::<OtelConfig>)
                .transpose()
                .map_err(|error| error.to_string())
        })
}

/// The exporters started for session tables: one per distinct table, started
/// on first use and kept.
#[derive(Default)]
pub struct SessionTableExporters {
    pipelines: std::sync::Mutex<HashMap<String, Arc<ExportPipeline>>>,
}

impl std::fmt::Debug for SessionTableExporters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionTableExporters").finish_non_exhaustive()
    }
}

impl SessionTableExporters {
    /// The exporter of `table`, started on first use, reading credential
    /// references and the status directory from `env`. `Ok(None)`: the table
    /// is disabled. `Err`: the table is refused or its exporter cannot start.
    pub(crate) fn pipeline_for(
        &self,
        table: &OtelConfig,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<Arc<ExportPipeline>>, ah_otel::launch::InstallError> {
        if !table.enabled {
            return Ok(None);
        }
        let key = serde_json::to_string(table).unwrap_or_default();
        let mut pipelines = self.pipelines.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pipeline) = pipelines.get(&key) {
            return Ok(Some(Arc::clone(pipeline)));
        }
        let pipeline =
            ah_otel::launch::start_pipeline(table, ah_otel::launch::component::SERVER, env)?;
        if let Some(pipeline) = &pipeline {
            pipelines.insert(key, Arc::clone(pipeline));
        }
        Ok(pipeline)
    }
}

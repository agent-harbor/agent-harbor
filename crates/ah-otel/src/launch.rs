// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a launcher hands telemetry to the processes it starts, and how each
//! process installs its own exporter (OpenTelemetry export, milestone M4).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Delivery to the
//! Proxy Processes" and § "Exporter Lifecycle". Three environment variables
//! cross process boundaries, none of which holds a credential:
//!
//! - [`TELEMETRY_OTEL_ENV`] (`AH_TELEMETRY_OTEL`): the resolved
//!   `[telemetry.otel]` table as JSON. A launcher that resolved its layered
//!   configuration exports it; a process that inherits it uses it instead of
//!   its own resolution ([`effective_table`]), because the launcher saw layers
//!   (the org/team database layers of the daemon, the session's repository)
//!   the child may not.
//! - [`TELEMETRY_SESSION_ENV`] (`AH_TELEMETRY_SESSION`): the session
//!   dimensions only the launcher knows ([`LaunchSessionAttributes`]), for
//!   the recorder's spans.
//! - [`crate::status::TELEMETRY_STATUS_DIR_ENV`]: where every process reports
//!   its exporter status.

use std::path::PathBuf;
use std::sync::Arc;

use ah_config_types::telemetry::OtelConfig;
use serde::{Deserialize, Serialize};

use crate::pipeline::{ExportPipeline, ExporterSettings, SettingsError, StartError};
use crate::status::{StatusTarget, TELEMETRY_STATUS_DIR_ENV, default_status_dir};

/// The `[telemetry.otel]` table, as JSON, handed to launched processes.
pub const TELEMETRY_OTEL_ENV: &str = "AH_TELEMETRY_OTEL";
/// The launcher-known session attributes, as JSON.
pub const TELEMETRY_SESSION_ENV: &str = "AH_TELEMETRY_SESSION";

/// The variables a launcher sets for the one launch it makes, and which a
/// process that serves many repositories must therefore never inherit or pass
/// on: the daemon discards them at startup and resolves its own table from the
/// host's layers, and its REST executor withholds them from every session it
/// launches, handing each session only the table resolved for that session
/// (`specs/OpenTelemetry-Observability-Export.md` § "Exporter Lifecycle").
/// Otherwise the repository an auto-spawned daemon was started from would
/// choose the export endpoint and content of every other repository's
/// sessions. `AH_TELEMETRY_STATUS_DIR` is not among them: it names a host-local
/// directory and routes nothing.
pub const LAUNCHER_SCOPED_VARIABLES: [&str; 2] = [TELEMETRY_OTEL_ENV, TELEMETRY_SESSION_ENV];

/// Component names reported in exporter status.
pub mod component {
    /// The `ah-server` daemon.
    pub const SERVER: &str = "ah-server";
    /// A recorder (`ah agent record`, or a direct launcher's in-process one).
    pub const RECORDER: &str = "ah-recorder";
    /// An `llm-api-proxy` entry point.
    pub const PROXY: &str = "llm-api-proxy";
    /// `ah telemetry test-export`.
    pub const CLI: &str = "ah-cli";
}

/// Why no exporter was installed although a table asked for one.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// The inherited variable is not a `[telemetry.otel]` table in JSON.
    #[error("{TELEMETRY_OTEL_ENV} is not a [telemetry.otel] table: {0}")]
    Parse(String),
    /// The table failed validation or names an unset variable.
    #[error(transparent)]
    Settings(#[from] SettingsError),
    /// The exporter could not start.
    #[error(transparent)]
    Start(#[from] StartError),
}

/// Where a process's effective table came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableSource {
    /// Inherited from the launcher ([`TELEMETRY_OTEL_ENV`]).
    Inherited,
    /// This process's own layered configuration.
    Configured,
}

/// The table a process uses: the inherited [`TELEMETRY_OTEL_ENV`] when it is
/// set (the launcher already resolved the layers, including some this
/// process cannot read), else `own`, the `[telemetry.otel]` table of its own
/// layered configuration. `Ok(None)`: no table at all.
///
/// The daemon never reaches this with an inherited table (it discards
/// [`LAUNCHER_SCOPED_VARIABLES`] at startup), and `ah` re-applies its trusted
/// layers' `enforced` pins to an inherited table before anything installs
/// from it (`ah_cli::telemetry::export_launch_env`).
pub fn effective_table(
    own: Option<OtelConfig>,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<(OtelConfig, TableSource)>, InstallError> {
    if let Some(json) = lookup(TELEMETRY_OTEL_ENV).filter(|v| !v.trim().is_empty()) {
        let config: OtelConfig =
            serde_json::from_str(&json).map_err(|error| InstallError::Parse(error.to_string()))?;
        return Ok(Some((config, TableSource::Inherited)));
    }
    Ok(own.map(|config| (config, TableSource::Configured)))
}

/// The environment a launcher exports to the processes it starts for
/// `config`: [`TELEMETRY_OTEL_ENV`] (also for a disabled table, so that a
/// child does not fall back to a table of its own) and the status directory
/// `status_dir`, when known. Refuses a table that fails validation: an
/// inline secret is never propagated.
pub fn launch_env(
    config: &OtelConfig,
    status_dir: Option<&std::path::Path>,
) -> Result<Vec<(String, String)>, SettingsError> {
    config.validate()?;
    let mut pairs = vec![(
        TELEMETRY_OTEL_ENV.to_string(),
        serde_json::to_string(config).expect("an OtelConfig always serializes"),
    )];
    if let Some(dir) = status_dir {
        pairs.push((
            TELEMETRY_STATUS_DIR_ENV.to_string(),
            dir.to_string_lossy().into_owned(),
        ));
    }
    Ok(pairs)
}

/// Start this process's exporter for `config`, reporting status as
/// `component`. `Ok(None)` when the table is disabled. `env` resolves the
/// table's credential references and the status directory.
pub fn start_pipeline(
    config: &OtelConfig,
    component: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<Arc<ExportPipeline>>, InstallError> {
    start_pipeline_with_instance_id(config, component, env, None)
}

/// [`start_pipeline`], with `service_instance_id` on the exporter's
/// resource ([`ExportPipeline::start_with_instance_id`]): the daemon's
/// stable id, so two machines' daemons export as two instances.
pub fn start_pipeline_with_instance_id(
    config: &OtelConfig,
    component: &str,
    env: &dyn Fn(&str) -> Option<String>,
    service_instance_id: Option<String>,
) -> Result<Option<Arc<ExportPipeline>>, InstallError> {
    config.validate().map_err(SettingsError::from)?;
    if !config.enabled {
        return Ok(None);
    }
    let settings = ExporterSettings::from_config(config, env)?.with_status(
        default_status_dir(|name| env(name).map(PathBuf::from))
            .map(|dir| StatusTarget::new(dir, component)),
    );
    Ok(Some(ExportPipeline::start_with_instance_id(
        settings,
        service_instance_id,
    )?))
}

/// The session dimensions a launcher knows and the recorder cannot observe
/// (spec § "Recorder spans": org, team, campaign, milestone, role, parent
/// session, sandbox type and the campaign key of the trace). Each is omitted
/// when unknown, never invented.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchSessionAttributes {
    /// `ah.org_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    /// `ah.team_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    /// `ah.campaign_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub campaign_id: Option<String>,
    /// `ah.milestone_id` (inside a milestone campaign only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<String>,
    /// `ah.role`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// `ah.parent_session_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// `ah.sandbox_type`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_type: Option<String>,
    /// The campaign key the trace id is derived from (the root session of
    /// the spawn DAG); names the `ah.campaign` span. Not an attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub campaign_key: Option<String>,
}

impl LaunchSessionAttributes {
    /// The attributes in [`TELEMETRY_SESSION_ENV`] as `lookup` resolves it.
    /// Unset or malformed: none (a malformed value is logged; telemetry
    /// never stops a launch).
    pub fn from_env_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        match lookup(TELEMETRY_SESSION_ENV).filter(|v| !v.trim().is_empty()) {
            Some(json) => serde_json::from_str(&json).unwrap_or_else(|error| {
                tracing::warn!(%error, "ignoring malformed {TELEMETRY_SESSION_ENV}");
                Self::default()
            }),
            None => Self::default(),
        }
    }

    /// The `(name, value)` pair a launcher exports, `None` when nothing is
    /// known.
    pub fn env_pair(&self) -> Option<(String, String)> {
        (self != &Self::default()).then(|| {
            (
                TELEMETRY_SESSION_ENV.to_string(),
                serde_json::to_string(self).expect("attributes always serialize"),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    //! No mocks: explicit environment maps.
    use super::*;

    #[test]
    fn inherited_table_wins_over_own_configuration() {
        let own = OtelConfig {
            enabled: true,
            endpoint: Some("http://127.0.0.1:1".into()),
            ..OtelConfig::default()
        };
        let inherited = OtelConfig {
            enabled: false,
            ..OtelConfig::default()
        };
        let json = serde_json::to_string(&inherited).unwrap();
        let (table, source) = effective_table(Some(own.clone()), |name| {
            (name == TELEMETRY_OTEL_ENV).then(|| json.clone())
        })
        .unwrap()
        .unwrap();
        assert_eq!((table, source), (inherited, TableSource::Inherited));
        let (table, source) = effective_table(Some(own.clone()), |_| None).unwrap().unwrap();
        assert_eq!((table, source), (own, TableSource::Configured));
        assert!(effective_table(None, |_| None).unwrap().is_none());
        assert!(matches!(
            effective_table(None, |_| Some("{".into())),
            Err(InstallError::Parse(_))
        ));
    }

    #[test]
    fn launch_env_refuses_inline_secrets_and_disabled_tables_start_nothing() {
        let mut config = OtelConfig::default();
        config.unrecognized.insert("api_key".into(), serde_json::json!("x"));
        assert!(launch_env(&config, None).is_err());
        let disabled = OtelConfig::default();
        let pairs = launch_env(&disabled, Some(std::path::Path::new("/s"))).unwrap();
        assert_eq!(pairs[0].0, TELEMETRY_OTEL_ENV);
        assert_eq!(pairs[1], (TELEMETRY_STATUS_DIR_ENV.into(), "/s".into()));
        assert!(start_pipeline(&disabled, component::CLI, &|_| None).unwrap().is_none());
    }

    #[test]
    fn session_attributes_round_trip() {
        let attributes = LaunchSessionAttributes {
            org_id: Some("org".into()),
            role: Some("reviewer".into()),
            ..Default::default()
        };
        let (name, value) = attributes.env_pair().unwrap();
        let back = LaunchSessionAttributes::from_env_lookup(|n| (n == name).then(|| value.clone()));
        assert_eq!(back, attributes);
        assert!(LaunchSessionAttributes::default().env_pair().is_none());
    }
}

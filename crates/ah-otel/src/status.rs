// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exporter status files: how `ah telemetry status` sees the exporters of
//! other processes (OpenTelemetry export, milestone M4).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "CLI Diagnostic
//! Surface". Every process that runs an [`crate::ExportPipeline`] — the
//! daemon, each recorder, each `llm-api-proxy` — owns its own queue and
//! counters. Each pipeline started with a [`StatusTarget`] has its export
//! worker (never the caller: no hot path touches the file) write a small JSON
//! file, `<dir>/<component>-<pid>-<instance>.json`, atomically (a temporary
//! file renamed over the old one) when it starts, at least every
//! [`STATUS_INTERVAL`] while it runs, after every export cycle, and a last
//! time, marked `stopped`, when it shuts down. [`read_status_dir`] collects
//! them into a [`StatusReport`], the document `ah telemetry status --json`
//! prints.
//!
//! The files hold counters, the preset, the protocol and the endpoint (which
//! validation guarantees carries no user-info); never a header, so never a
//! credential. A file that has not been refreshed for its own
//! `stale_after_ms` belongs to a process that died without shutting down: it
//! is reported `stale` and left out of the totals, and any file older than
//! [`RETENTION`] is removed by the reader.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Environment variable naming the status directory, exported by a launcher
/// to the processes it starts so that they report where its
/// `ah telemetry status` looks.
pub const TELEMETRY_STATUS_DIR_ENV: &str = "AH_TELEMETRY_STATUS_DIR";

/// The longest a running worker goes without refreshing its file (except
/// while an export request is in flight, bounded by `export_timeout`).
pub const STATUS_INTERVAL: Duration = Duration::from_secs(1);

/// How long a status file is kept after its last update.
pub const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// Where a pipeline reports its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusTarget {
    /// The status directory.
    pub dir: PathBuf,
    /// The reporting component: `ah-server`, `ah-recorder`, `llm-api-proxy`,
    /// `ah-cli`.
    pub component: String,
}

impl StatusTarget {
    /// A target in `dir` for `component`.
    pub fn new(dir: impl Into<PathBuf>, component: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            component: component.into(),
        }
    }

    /// A target in the directory [`default_status_dir`] resolves, when there
    /// is one.
    pub fn from_env(component: impl Into<String>) -> Option<Self> {
        default_status_dir(|name| std::env::var_os(name).map(PathBuf::from))
            .map(|dir| Self::new(dir, component))
    }
}

/// The status directory: [`TELEMETRY_STATUS_DIR_ENV`], else
/// `$XDG_STATE_HOME/agent-harbor/telemetry` (`~/.local/state/…`) on Unix and
/// `%LOCALAPPDATA%\agent-harbor\telemetry` on Windows. `None` when none of
/// those can be determined (status is then not reported, and export works
/// unchanged).
pub fn default_status_dir(var: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    if let Some(dir) = var(TELEMETRY_STATUS_DIR_ENV).filter(|d| !d.as_os_str().is_empty()) {
        return Some(dir);
    }
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else {
        var("XDG_STATE_HOME")
            .filter(|d| d.is_absolute())
            .or_else(|| var("HOME").map(|home| home.join(".local").join("state")))
    }?;
    Some(base.join("agent-harbor").join("telemetry"))
}

/// One `ah.otel.exporter.dropped_items` series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedCount {
    /// `ah.otel.signal`: `spans` or `metrics`.
    pub signal: String,
    /// `ah.otel.reason`: `queue_full`, `timeout` or `upstream_error`.
    pub reason: String,
    /// Items dropped.
    pub count: u64,
}

/// What one pipeline reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessStatus {
    /// The reporting component.
    pub component: String,
    /// Its process id.
    pub pid: u32,
    /// The pipeline's number within its process.
    pub instance: u64,
    /// The preset (`langfuse`, `datadog`, `grafana`, `honeycomb`, `custom`).
    pub preset: String,
    /// `otlp-http` or `otlp-grpc`.
    pub protocol: String,
    /// The collector base URL (validated to carry no user-info).
    pub endpoint: String,
    /// When the pipeline started (Unix milliseconds).
    pub started_at_unix_ms: u64,
    /// When this file was written (Unix milliseconds).
    pub updated_at_unix_ms: u64,
    /// A file not refreshed for this long is stale (the process died).
    pub stale_after_ms: u64,
    /// The pipeline shut down; these are its final counters.
    pub stopped: bool,
    /// Spans waiting in the queue.
    pub queue_depth: usize,
    /// The queue's capacity (`max_queue_size`).
    pub max_queue_size: usize,
    /// Spans the collector accepted.
    pub exported_spans: u64,
    /// Metric data points the collector accepted.
    pub exported_metric_points: u64,
    /// `ah.otel.exporter.dropped_items`, all series.
    pub dropped_items: u64,
    /// `ah.otel.exporter.dropped_items` per series.
    pub dropped: Vec<DroppedCount>,
    /// Secret occurrences the scrubber replaced before queueing.
    pub redactions_applied: u64,
}

impl ProcessStatus {
    /// The file this status is written to under `dir`.
    pub fn path_in(&self, dir: &Path) -> PathBuf {
        dir.join(format!(
            "{}-{}-{}.json",
            sanitize(&self.component),
            self.pid,
            self.instance
        ))
    }
}

fn sanitize(component: &str) -> String {
    component
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Milliseconds since the Unix epoch.
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Write `status` into `dir` atomically (temporary file, then rename), so a
/// reader never sees a partial document. Creates `dir` (owner-only on Unix).
pub fn write_status(dir: &Path, status: &ProcessStatus) -> std::io::Result<()> {
    create_private_dir(dir)?;
    let path = status.path_in(dir);
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_vec_pretty(status).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, &path)
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// One process's status as `ah telemetry status` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportedProcess {
    /// What the process wrote.
    #[serde(flatten)]
    pub status: ProcessStatus,
    /// Not refreshed within its `stale_after_ms` and not stopped: the
    /// process died without shutting its exporter down.
    pub stale: bool,
    /// Running and fresh.
    pub active: bool,
}

/// The sums over the active processes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StatusTotals {
    /// Active exporters.
    pub active_exporters: usize,
    /// Spans waiting in their queues.
    pub queue_depth: usize,
    /// Spans accepted by their collectors.
    pub exported_spans: u64,
    /// Metric points accepted by their collectors.
    pub exported_metric_points: u64,
    /// Items they dropped.
    pub dropped_items: u64,
    /// Secret occurrences their scrubbers replaced.
    pub redactions_applied: u64,
}

/// Every exporter's status in one directory.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StatusReport {
    /// The directory read.
    pub status_dir: String,
    /// Every process with a status file, newest update first.
    pub processes: Vec<ReportedProcess>,
    /// Sums over the active processes.
    pub totals: StatusTotals,
}

/// Read every status file in `dir` as of `now_ms`. A missing directory is an
/// empty report; an unreadable or malformed file is skipped (a writer may be
/// mid-rename on a platform without atomic replace); a file older than
/// [`RETENTION`] is removed.
pub fn read_status_dir(dir: &Path, now_ms: u64) -> std::io::Result<StatusReport> {
    let mut report = StatusReport {
        status_dir: dir.display().to_string(),
        ..StatusReport::default()
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(status) = serde_json::from_slice::<ProcessStatus>(&bytes) else {
            continue;
        };
        let age = now_ms.saturating_sub(status.updated_at_unix_ms);
        if age > RETENTION.as_millis() as u64 {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let stale = !status.stopped && age > status.stale_after_ms;
        let active = !status.stopped && !stale;
        if active {
            let totals = &mut report.totals;
            totals.active_exporters += 1;
            totals.queue_depth += status.queue_depth;
            totals.exported_spans += status.exported_spans;
            totals.exported_metric_points += status.exported_metric_points;
            totals.dropped_items += status.dropped_items;
            totals.redactions_applied += status.redactions_applied;
        }
        report.processes.push(ReportedProcess {
            status,
            stale,
            active,
        });
    }
    report.processes.sort_by(|a, b| {
        b.status
            .updated_at_unix_ms
            .cmp(&a.status.updated_at_unix_ms)
            .then_with(|| a.status.component.cmp(&b.status.component))
    });
    Ok(report)
}

/// This process's configured exporter, as `ah telemetry status` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConfiguredExporter {
    /// Whether export is enabled.
    pub enabled: bool,
    /// The preset.
    pub preset: String,
    /// `otlp-http` or `otlp-grpc`.
    pub protocol: String,
    /// The resolved endpoint (the preset's environment-aware default when
    /// none is configured), when it resolves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Where the table came from: `inherited` (`AH_TELEMETRY_OTEL`) or
    /// `configuration`.
    pub source: String,
    /// Why the table cannot export (a validation error or a missing
    /// credential, naming the key and the variable), when it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ConfiguredExporter {
    /// Describe `config` (from `source`), resolving its preset with `env`.
    /// Credential values are resolved only to report a missing one; none is
    /// kept.
    pub fn describe(
        config: &ah_config_types::telemetry::OtelConfig,
        source: crate::launch::TableSource,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        use ah_config_types::telemetry::OtelProtocol;
        let protocol = |p: OtelProtocol| match p {
            OtelProtocol::OtlpHttp => "otlp-http".to_string(),
            OtelProtocol::OtlpGrpc => "otlp-grpc".to_string(),
        };
        let mut described = Self {
            enabled: config.enabled,
            preset: serde_json::to_value(config.effective_preset())
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
            protocol: protocol(config.effective_protocol()),
            endpoint: config.effective_endpoint().map(str::to_string),
            source: match source {
                crate::launch::TableSource::Inherited => "inherited".into(),
                crate::launch::TableSource::Configured => "configuration".into(),
            },
            error: None,
        };
        match crate::ExporterSettings::from_config(config, env) {
            Ok(settings) => {
                described.endpoint = Some(settings.endpoint);
                described.protocol = protocol(settings.protocol);
            }
            Err(error) => described.error = Some(error.to_string()),
        }
        described
    }
}

/// The document `ah telemetry status --json` prints: this process's
/// configured exporter and every exporter's reported status.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StatusDocument {
    /// The `[telemetry.otel]` table this process resolves (`None`: none).
    pub configured: Option<ConfiguredExporter>,
    /// Every exporter's status.
    #[serde(flatten)]
    pub report: StatusReport,
}

/// The `ah telemetry status` document: the effective `[telemetry.otel]`
/// table (the inherited `AH_TELEMETRY_OTEL`, else `own`, this process's
/// layered configuration) and every exporter's status in the status
/// directory `lookup` resolves. `ah telemetry status --json` prints exactly
/// this, serialized.
pub fn status_document(
    own: Option<&ah_config_types::telemetry::OtelConfig>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<StatusDocument, StatusError> {
    let configured = crate::launch::effective_table(own.cloned(), lookup)
        .map_err(|error| StatusError::Table(error.to_string()))?
        .map(|(table, source)| ConfiguredExporter::describe(&table, source, lookup));
    let report = match default_status_dir(|name| lookup(name).map(PathBuf::from)) {
        Some(dir) => read_status_dir(&dir, now_unix_ms()).map_err(|error| StatusError::Read {
            dir: dir.display().to_string(),
            reason: error.to_string(),
        })?,
        None => StatusReport::default(),
    };
    Ok(StatusDocument { configured, report })
}

/// Why [`status_document`] failed.
#[derive(Debug, thiserror::Error)]
pub enum StatusError {
    /// The inherited table is malformed.
    #[error("{0}")]
    Table(String),
    /// The status directory cannot be read.
    #[error("cannot read the telemetry status directory {dir}: {reason}")]
    Read {
        /// The directory.
        dir: String,
        /// Why.
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    //! No mocks: real files in a temporary directory.
    use super::*;

    fn status(component: &str, pid: u32, updated: u64, stopped: bool) -> ProcessStatus {
        ProcessStatus {
            component: component.into(),
            pid,
            instance: 0,
            preset: "custom".into(),
            protocol: "otlp-http".into(),
            endpoint: "http://127.0.0.1:4318".into(),
            started_at_unix_ms: 0,
            updated_at_unix_ms: updated,
            stale_after_ms: 10_000,
            stopped,
            queue_depth: 3,
            max_queue_size: 10,
            exported_spans: 5,
            exported_metric_points: 1,
            dropped_items: 7,
            dropped: vec![DroppedCount {
                signal: "spans".into(),
                reason: "queue_full".into(),
                count: 7,
            }],
            redactions_applied: 2,
        }
    }

    #[test]
    fn report_sums_active_processes_and_flags_stale_and_stopped_ones() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_000_000_000;
        write_status(dir.path(), &status("llm-api-proxy", 1, now - 100, false)).unwrap();
        write_status(dir.path(), &status("ah-recorder", 2, now - 50_000, false)).unwrap();
        write_status(dir.path(), &status("ah-server", 3, now - 10, true)).unwrap();
        let old = status("ah-cli", 4, now - RETENTION.as_millis() as u64 - 1, true);
        write_status(dir.path(), &old).unwrap();
        std::fs::write(dir.path().join("garbage.json"), b"{").unwrap();

        let report = read_status_dir(dir.path(), now).unwrap();
        assert_eq!(report.processes.len(), 3);
        assert_eq!(report.totals.active_exporters, 1);
        assert_eq!(report.totals.dropped_items, 7);
        let by = |c: &str| report.processes.iter().find(|p| p.status.component == c).unwrap();
        assert!(by("llm-api-proxy").active);
        assert!(by("ah-recorder").stale);
        assert!(!by("ah-server").active && !by("ah-server").stale);
        assert!(!old.path_in(dir.path()).exists(), "expired file removed");
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["processes"][0]["component"], "ah-server");
        assert_eq!(json["totals"]["dropped_items"], 7);
    }

    #[test]
    fn default_dir_prefers_the_variable() {
        let dir = default_status_dir(|name| {
            (name == TELEMETRY_STATUS_DIR_ENV).then(|| PathBuf::from("/x/status"))
        });
        assert_eq!(dir, Some(PathBuf::from("/x/status")));
        if !cfg!(windows) {
            let dir = default_status_dir(|name| (name == "HOME").then(|| PathBuf::from("/home/u")));
            assert_eq!(
                dir,
                Some(PathBuf::from("/home/u/.local/state/agent-harbor/telemetry"))
            );
        }
    }
}

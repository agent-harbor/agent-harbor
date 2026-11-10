// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenTelemetry export in the `ah` process: the `[telemetry.otel]` table of
//! the layered configuration, its hand-off to launched processes, the
//! recorder's and the daemon's exporters, and the `ah telemetry` commands
//! (OpenTelemetry-Observability-Export milestone M4).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Turnkey Vendor
//! Presets & Configuration", § "Delivery to the Proxy Processes",
//! § "Exporter Lifecycle" and § "CLI Diagnostic Surface".
//!
//! - **Hand-off.** At startup `ah` resolves `[telemetry.otel]` from its
//!   layered configuration (system, user, workspace, repository
//!   `.agents/config.toml`, repo-user, the DB workspace layer, `AH_*`
//!   variables, CLI) and exports it as `AH_TELEMETRY_OTEL`, with the status
//!   directory, into its own environment ([`export_launch_env`]), so every
//!   process it launches — the `llm-api-proxy` entry points (`proxy`,
//!   `raw-tls-mitm`, `raw-tls-mitm-launch`), `ah agent record`, a nested
//!   `ah` — inherits it. A process that already inherited
//!   `AH_TELEMETRY_OTEL` keeps the launcher's table
//!   ([`ah_otel::launch::effective_table`]), with the `enforced` pins of its
//!   own trusted layers re-applied to it ([`pinned_inherited_table`]).
//! - **Daemon process.** A daemon serves every repository on the host, so it
//!   neither keeps an inherited table nor resolves one from the directory it
//!   was started in: [`export_daemon_launch_env`] discards
//!   [`ah_otel::LAUNCHER_SCOPED_VARIABLES`] and exports the table of the
//!   host's own layers (system, user, environment). Its REST executor hands
//!   each session the table of that session's own configuration.
//! - **Recorder.** `ah agent record` and the direct launchers' in-process
//!   recorder build [`ah_recorder::telemetry::RecorderOtelSetup`] with
//!   [`recorder_otel_setup`]: an exporter of their own, the recorder's
//!   telemetry shield, and the session attributes the launcher handed over in
//!   `AH_TELEMETRY_SESSION`. [`RecorderExport::finish`] flushes it when the
//!   recording ends.
//! - **Daemon.** [`DaemonTelemetry`] installs the daemon's exporter at
//!   startup and flushes it at shutdown.
//! - **Commands.** `ah telemetry status [--json]` and
//!   `ah telemetry test-export` ([`TelemetryArgs`]).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::policy_floor::ConfigScopeTier;
use ah_config_types::telemetry::OtelConfig;
use ah_otel::launch::{InstallError, TableSource, component, effective_table};
use ah_otel::status::{StatusDocument, default_status_dir};
use ah_otel::{
    Attribute, ContentPolicy, ExportPipeline, KnownValueScanner, SpanKind, SpanRecord,
    TelemetryEmitter, TelemetryShield, TraceContext,
};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};

/// How long a recorder, the daemon or `test-export` waits for its final
/// export at shutdown. Bounded: a hung collector must not hold an exit.
pub const SHUTDOWN_FLUSH: Duration = Duration::from_secs(5);

/// The daemon's final-export bound: shorter, because the whole daemon
/// shutdown runs under the watchdog's deadline
/// (`specs/Auto-Daemonization.md`, `AH_DAEMON_SHUTDOWN_DEADLINE_SECS`).
pub const DAEMON_SHUTDOWN_FLUSH: Duration = Duration::from_secs(2);

/// The `[telemetry.otel]` table of a merged configuration document, when one
/// is set. A table that does not deserialize is an error (it is never
/// silently treated as "no telemetry").
pub fn otel_table_from_resolved(resolved_json: &serde_json::Value) -> Result<Option<OtelConfig>> {
    match resolved_json.get("telemetry").and_then(|telemetry| telemetry.get("otel")) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(table) => serde_json::from_value(table.clone())
            .map(Some)
            .context("[telemetry.otel] is not a valid table"),
    }
}

/// The status directory this process reports to and reads from.
pub fn status_dir(lookup: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    default_status_dir(|name| lookup(name).map(PathBuf::from))
}

/// The variables to export to launched processes for this process's
/// configuration `own` under environment `lookup`: none when a launcher
/// already handed this process `AH_TELEMETRY_OTEL` (it is inherited as is)
/// or when no layer sets `[telemetry.otel]`; otherwise the table and the
/// status directory. A table that fails validation (an inline credential, a
/// malformed endpoint) is an error and is never exported.
pub fn launch_env_for(
    own: Option<&OtelConfig>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<(String, String)>, ah_otel::SettingsError> {
    if lookup(ah_otel::TELEMETRY_OTEL_ENV).is_some_and(|value| !value.trim().is_empty()) {
        return Ok(Vec::new());
    }
    match own {
        Some(table) => ah_otel::launch::launch_env(table, status_dir(lookup).as_deref()),
        None => Ok(Vec::new()),
    }
}

/// The dotted path of the table in the configuration document.
const OTEL_TABLE_PATH: &str = "telemetry.otel";

/// An inherited `AH_TELEMETRY_OTEL` (`inherited_json`) with the `enforced`
/// pins of this process's own trusted layers re-applied to it: every pin
/// (`provenance.pinned_by`) on `[telemetry.otel]`, on a table containing it or
/// on a key inside it, bound by a layer whose tier is `configured` (the system
/// and user files, the database layers, an enrolled workspace file), takes
/// the value `resolved_json` holds there — or none, for a key pinned at its
/// default. `Ok(None)`: no such pin changes the inherited table.
///
/// Why (`specs/Configuration.md` § "Non-overridable pins (generalized)"): a
/// pin masks the key out of every layer above the pinning one, and an
/// inherited table — from a launcher, or from the user's shell — stands where
/// the environment does, above them all. Untrusted (repository) and
/// invoking-user pins are not applied: they cannot outrank the launcher, and
/// letting a repository's pin rewrite a launcher's endpoint would hand that
/// repository the export route.
pub fn pinned_inherited_table(
    inherited_json: &str,
    resolved_json: &serde_json::Value,
    provenance: &config_core::provenance::Provenance,
) -> Result<Option<OtelConfig>, InstallError> {
    let parse = |error: serde_json::Error| InstallError::Parse(error.to_string());
    let mut table: serde_json::Value = serde_json::from_str(inherited_json).map_err(parse)?;
    let own = resolved_json.get("telemetry").and_then(|telemetry| telemetry.get("otel"));
    let mut changed = false;
    for (pin, scope) in &provenance.pinned_by {
        if provenance.trust_tier(*scope) != ConfigScopeTier::Configured {
            continue;
        }
        if config_core::provenance::path_covers(pin, OTEL_TABLE_PATH) {
            let pinned = own.cloned().unwrap_or_else(|| serde_json::json!({}));
            changed |= table != pinned;
            table = pinned;
        } else if let Some(rest) = pin.strip_prefix("telemetry.otel.") {
            let segments: Vec<&str> = rest.split('.').collect();
            let pinned = own.and_then(|own| json_at(own, &segments)).cloned();
            changed |= set_json_at(&mut table, &segments, pinned);
        }
    }
    if !changed {
        return Ok(None);
    }
    serde_json::from_value(table).map(Some).map_err(parse)
}

/// The value at `segments` under `value`.
fn json_at<'a>(value: &'a serde_json::Value, segments: &[&str]) -> Option<&'a serde_json::Value> {
    segments.iter().try_fold(value, |value, segment| value.get(*segment))
}

/// Set (`Some`) or remove (`None`) the value at `segments` under `value`,
/// creating the intermediate tables a set needs. Whether anything changed.
fn set_json_at(
    value: &mut serde_json::Value,
    segments: &[&str],
    new: Option<serde_json::Value>,
) -> bool {
    let Some((last, parents)) = segments.split_last() else {
        return false;
    };
    let Some(new) = new else {
        // Remove: only what exists.
        let parent = parents.iter().try_fold(&mut *value, |value, segment| value.get_mut(*segment));
        return parent
            .and_then(serde_json::Value::as_object_mut)
            .is_some_and(|object| object.remove(*last).is_some());
    };
    let mut current = value;
    for segment in parents {
        if !current.is_object() {
            *current = serde_json::json!({});
        }
        current = current
            .as_object_mut()
            .expect("an object, made so above")
            .entry(segment.to_string())
            .or_insert_with(|| serde_json::json!({}));
    }
    if !current.is_object() {
        *current = serde_json::json!({});
    }
    let object = current.as_object_mut().expect("an object, made so above");
    object.insert(last.to_string(), new.clone()).as_ref() != Some(&new)
}

/// Export this process's `[telemetry.otel]` table to every process it will
/// launch (see the module documentation). Call once at startup, before any
/// launch, from a process that does not run the daemon (that one calls
/// [`export_daemon_launch_env`]). An inherited table is kept, with the
/// trusted layers' pins of `provenance` re-applied
/// ([`pinned_inherited_table`]). A refused table is logged and nothing is
/// exported: telemetry never stops `ah`.
pub fn export_launch_env(
    resolved_json: &serde_json::Value,
    provenance: &config_core::provenance::Provenance,
) {
    if let Some(inherited) = std::env::var(ah_otel::TELEMETRY_OTEL_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        match pinned_inherited_table(&inherited, resolved_json, provenance) {
            Ok(None) => {}
            Ok(Some(pinned)) => {
                // A pinned table that no longer validates is replaced by a
                // disabled one: the pins win, and nothing unvalidated is
                // exported.
                let pairs = ah_otel::launch::launch_env(&pinned, None).unwrap_or_else(|error| {
                    tracing::error!(
                        %error,
                        "the pinned [telemetry.otel] table is refused; OpenTelemetry export disabled"
                    );
                    ah_otel::launch::launch_env(&OtelConfig::default(), None)
                        .expect("the default, disabled table is valid")
                });
                tracing::info!(
                    "re-applied this host's enforced [telemetry.otel] pins to the inherited table"
                );
                for (name, value) in pairs {
                    // Safety: as below.
                    unsafe { std::env::set_var(name, value) };
                }
            }
            // Left as inherited: every process that installs from it refuses
            // it the same way and exports nothing (`process_table`).
            Err(error) => {
                tracing::error!(%error, "OpenTelemetry export disabled");
            }
        }
        return;
    }
    let own = match otel_table_from_resolved(resolved_json) {
        Ok(own) => own,
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "OpenTelemetry export disabled");
            return;
        }
    };
    match launch_env_for(own.as_ref(), &|name| std::env::var(name).ok()) {
        Ok(pairs) => set_self_exported(pairs),
        Err(error) => {
            tracing::error!(%error, "OpenTelemetry export disabled");
        }
    }
}

/// Set `pairs`, this process's own table and status directory, in its
/// environment, remembering the table as its own ([`SELF_EXPORTED_TABLE`]).
fn set_self_exported(pairs: Vec<(String, String)>) {
    for (name, value) in pairs {
        if name == ah_otel::TELEMETRY_OTEL_ENV {
            let _ = SELF_EXPORTED_TABLE.set(value.clone());
        }
        // Safety: called from `main` during single-threaded startup,
        // before any agent, proxy or recorder is launched (the same
        // contract as `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`).
        unsafe { std::env::set_var(name, value) };
    }
}

/// The variables the daemon exports to what it launches itself, for the
/// host's own merged configuration `host` under environment `lookup`: the
/// table of the host's layers (system, user, environment — never the
/// workspace or repository of the directory the daemon was started from) and
/// the status directory. An inherited [`ah_otel::LAUNCHER_SCOPED_VARIABLES`]
/// is ignored: it is the table of whichever repository's `ah` spawned the
/// daemon.
pub fn daemon_launch_env_for(
    host: &serde_json::Value,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<(String, String)>> {
    let own = otel_table_from_resolved(host)?;
    let without_launcher = |name: &str| {
        if ah_otel::LAUNCHER_SCOPED_VARIABLES.contains(&name) {
            None
        } else {
            lookup(name)
        }
    };
    Ok(launch_env_for(own.as_ref(), &without_launcher)?)
}

/// [`export_launch_env`] for a process that runs the daemon (`ah server
/// start`, `ah daemon serve`, the access point): discard the inherited
/// [`ah_otel::LAUNCHER_SCOPED_VARIABLES`] and export the table of the host's
/// own layers ([`daemon_launch_env_for`] over
/// [`crate::config::load_host_config`]). The daemon is shared by every
/// repository on the host, so the one that happened to start it must not
/// choose its export route (`specs/OpenTelemetry-Observability-Export.md`
/// § "Exporter Lifecycle"; the rule `daemon.idle-timeout-secs` follows,
/// `specs/Auto-Daemonization.md` § "Activity and idle shutdown"). Call once at
/// startup, before anything is launched. A host configuration that cannot be
/// loaded is logged, and the daemon exports nothing.
pub fn export_daemon_launch_env() {
    if std::env::var_os(ah_otel::TELEMETRY_OTEL_ENV).is_some() {
        tracing::info!(
            "ignoring the inherited AH_TELEMETRY_OTEL: the daemon exports with the host's own [telemetry.otel]"
        );
    }
    for name in ah_otel::LAUNCHER_SCOPED_VARIABLES {
        // Safety: as in `set_self_exported`.
        unsafe { std::env::remove_var(name) };
    }
    let pairs = crate::config::load_host_config().and_then(|host| {
        daemon_launch_env_for(&host.resolved_json, &|name| std::env::var(name).ok())
    });
    match pairs {
        Ok(pairs) => set_self_exported(pairs),
        Err(error) => {
            tracing::error!(
                error = %format!("{error:#}"),
                "the daemon's OpenTelemetry export is disabled"
            );
        }
    }
}

/// The `AH_TELEMETRY_OTEL` value [`export_launch_env`] exported from this
/// process's own configuration (so `ah telemetry status` does not report its
/// own table as inherited).
static SELF_EXPORTED_TABLE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The process environment, without the `AH_TELEMETRY_OTEL` this process
/// exported itself: what a launcher handed it.
fn inherited_environment(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    if name == ah_otel::TELEMETRY_OTEL_ENV && SELF_EXPORTED_TABLE.get() == Some(&value) {
        return None;
    }
    Some(value)
}

/// This process's effective table: the inherited `AH_TELEMETRY_OTEL`, else
/// none (by the time anything installs an exporter, [`export_launch_env`]
/// has exported the process's own table into its environment).
fn process_table(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<(OtelConfig, TableSource)>, InstallError> {
    effective_table(None, lookup)
}

/// A recorder's exporter: the setup handed to the recorder
/// ([`ah_tui::record::RecordArgs::otel`]) and the pipeline to flush when the
/// recording ends.
#[derive(Debug)]
pub struct RecorderExport {
    /// What the recorder exports with.
    pub setup: ah_recorder::telemetry::RecorderOtelSetup,
    pipeline: Arc<ExportPipeline>,
}

impl RecorderExport {
    /// Flush the recorder's exporter (bounded by [`SHUTDOWN_FLUSH`]): call
    /// when the recording ended, on every exit path.
    pub async fn finish(&self) {
        if !self.pipeline.flush(SHUTDOWN_FLUSH).await {
            tracing::warn!(
                "the recorder's OpenTelemetry exporter did not finish its final export in time"
            );
        }
    }
}

/// The recorder's exporter for `table` under environment `lookup`, or
/// `None` when the table is disabled. The emitter uses the recorder's
/// telemetry shield ([`ah_recorder::telemetry::recorder_telemetry_shield`])
/// and the table's content policy; the attributes are the ones the launcher
/// handed over in `AH_TELEMETRY_SESSION`.
pub fn recorder_otel_setup_for(
    table: &OtelConfig,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<RecorderExport>, InstallError> {
    let Some(pipeline) = ah_otel::launch::start_pipeline(table, component::RECORDER, lookup)?
    else {
        return Ok(None);
    };
    let emitter = TelemetryEmitter::new(
        Arc::clone(&pipeline),
        ah_recorder::telemetry::recorder_telemetry_shield(),
        ContentPolicy::from_config(table),
    );
    let launch = ah_otel::LaunchSessionAttributes::from_env_lookup(lookup);
    Ok(Some(RecorderExport {
        setup: ah_recorder::telemetry::RecorderOtelSetup {
            emitter,
            attributes: ah_recorder::telemetry::SessionAttributes::from_launcher(&launch),
        },
        pipeline,
    }))
}

/// The recorder's exporter for this process ([`recorder_otel_setup_for`]
/// over its effective table). `None` when nothing is configured, export is
/// disabled, or the table is refused (logged: telemetry never stops a
/// recording).
pub fn recorder_otel_setup() -> Option<RecorderExport> {
    let lookup = |name: &str| std::env::var(name).ok();
    let result = process_table(&lookup).and_then(|table| match table {
        Some((table, _)) => recorder_otel_setup_for(&table, &lookup),
        None => Ok(None),
    });
    match result {
        Ok(export) => export,
        Err(error) => {
            tracing::error!(%error, "the recorder's OpenTelemetry export is disabled");
            None
        }
    }
}

/// The daemon's exporter (`ah server start`): installed at startup from the
/// daemon's effective table — the host's own, which [`export_daemon_launch_env`]
/// exported — and flushed at shutdown.
#[derive(Debug, Default)]
pub struct DaemonTelemetry {
    pipeline: Option<Arc<ExportPipeline>>,
}

impl DaemonTelemetry {
    /// Install the daemon's exporter, when its table enables one. A refused
    /// table is logged and the daemon runs without export.
    pub fn install() -> Self {
        let lookup = |name: &str| std::env::var(name).ok();
        let result = process_table(&lookup).and_then(|table| match table {
            Some((table, _)) => ah_otel::launch::start_pipeline(&table, component::SERVER, &lookup),
            None => Ok(None),
        });
        match result {
            Ok(Some(pipeline)) => {
                tracing::info!(
                    endpoint = %pipeline.settings().endpoint,
                    "OpenTelemetry export enabled for the daemon"
                );
                Self {
                    pipeline: Some(pipeline),
                }
            }
            Ok(None) => Self::default(),
            Err(error) => {
                tracing::error!(%error, "the daemon's OpenTelemetry export is disabled");
                Self::default()
            }
        }
    }

    /// The daemon's exporter, when installed.
    pub fn pipeline(&self) -> Option<&Arc<ExportPipeline>> {
        self.pipeline.as_ref()
    }

    /// Flush and stop the exporter (bounded by [`DAEMON_SHUTDOWN_FLUSH`]).
    pub async fn shutdown(self) {
        if let Some(pipeline) = self.pipeline {
            if !pipeline.flush(DAEMON_SHUTDOWN_FLUSH).await {
                tracing::warn!(
                    "the daemon's OpenTelemetry exporter did not finish its final export in time"
                );
            }
        }
    }
}

/// `ah telemetry`: inspect and test OpenTelemetry export.
#[derive(Args, Debug, Clone)]
pub struct TelemetryArgs {
    /// The subcommand.
    #[command(subcommand)]
    pub command: TelemetryCommand,
}

/// `ah telemetry` subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum TelemetryCommand {
    /// Show the configured exporter and every running exporter's queue
    /// depth, exported span and metric counts, dropped items and secret-shield
    /// redactions.
    Status {
        /// Print the status document as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Send a synthetic `ah.campaign` -> `ah.session` -> `gen_ai.chat` trace
    /// carrying a canary secret through the secret shield and the configured
    /// exporter, and verify that the collector accepted it (2xx) and that the
    /// canary was replaced before serialization.
    TestExport {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
        /// How long to wait for the collector, in seconds.
        #[arg(long, default_value_t = 15)]
        timeout_secs: u64,
    },
}

impl TelemetryArgs {
    /// Run the command against the resolved configuration document
    /// `resolved_json`.
    pub async fn run(&self, resolved_json: &serde_json::Value, global_json: bool) -> Result<()> {
        let lookup = inherited_environment;
        let own = otel_table_from_resolved(resolved_json)?;
        let mut out = std::io::stdout();
        match &self.command {
            TelemetryCommand::Status { json } => {
                let document = status_document(own.as_ref(), &lookup)?;
                write_status(&mut out, &document, *json || global_json)
            }
            TelemetryCommand::TestExport { json, timeout_secs } => {
                let (table, _) = effective_table(own, lookup)?
                    .context("no [telemetry.otel] table is configured")?;
                let outcome =
                    test_export(&table, &lookup, Duration::from_secs(*timeout_secs)).await?;
                write_test_export(&mut out, &outcome, *json || global_json)?;
                outcome.verdict()
            }
        }
    }
}

/// The `ah telemetry status` document
/// ([`ah_otel::status::status_document`]): the effective table and every
/// exporter's status in the status directory `lookup` resolves.
pub fn status_document(
    own: Option<&OtelConfig>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<StatusDocument> {
    Ok(ah_otel::status::status_document(own, lookup)?)
}

/// Print `document` as JSON, or as text.
pub fn write_status(
    out: &mut dyn std::io::Write,
    document: &StatusDocument,
    json: bool,
) -> Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, document)?;
        writeln!(out)?;
        return Ok(());
    }
    match &document.configured {
        None => writeln!(
            out,
            "OpenTelemetry export: not configured ([telemetry.otel])"
        )?,
        Some(configured) => {
            writeln!(
                out,
                "OpenTelemetry export: {} (preset {}, {} {}, from {})",
                if configured.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                configured.preset,
                configured.protocol,
                configured.endpoint.as_deref().unwrap_or("<no endpoint>"),
                configured.source,
            )?;
            if let Some(error) = &configured.error {
                writeln!(out, "  cannot export: {error}")?;
            }
        }
    }
    let totals = &document.report.totals;
    writeln!(
        out,
        "Active exporters: {} — queue {}, exported {} spans / {} metric points, dropped {}, redactions {}",
        totals.active_exporters,
        totals.queue_depth,
        totals.exported_spans,
        totals.exported_metric_points,
        totals.dropped_items,
        totals.redactions_applied
    )?;
    for process in &document.report.processes {
        let status = &process.status;
        let state = if process.active {
            "active"
        } else if process.stale {
            "stale"
        } else {
            "stopped"
        };
        writeln!(
            out,
            "  {} pid {} [{state}] {} {}: queue {}/{}, exported {} spans / {} metric points, dropped {}, redactions {}",
            status.component,
            status.pid,
            status.preset,
            status.endpoint,
            status.queue_depth,
            status.max_queue_size,
            status.exported_spans,
            status.exported_metric_points,
            status.dropped_items,
            status.redactions_applied
        )?;
        for dropped in &status.dropped {
            writeln!(
                out,
                "      dropped {} {} ({})",
                dropped.count, dropped.signal, dropped.reason
            )?;
        }
    }
    Ok(())
}

/// The result of `ah telemetry test-export`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct TestExportOutcome {
    /// The collector endpoint.
    pub endpoint: String,
    /// The preset.
    pub preset: String,
    /// Spans the collector accepted (2xx / gRPC OK).
    pub exported_spans: u64,
    /// Metric points the collector accepted.
    pub exported_metric_points: u64,
    /// Items the exporter dropped (refused, timed out).
    pub dropped_items: u64,
    /// Canary occurrences the shield replaced before the span was queued.
    pub canary_redactions: usize,
    /// The synthetic trace's id.
    pub trace_id: String,
}

impl TestExportOutcome {
    /// Whether the collector accepted the whole synthetic trace.
    pub fn accepted(&self) -> bool {
        self.exported_spans >= SYNTHETIC_SPANS && self.dropped_items == 0
    }

    /// `Ok` when the collector accepted the trace and the canary was
    /// replaced; otherwise an error saying which check failed.
    pub fn verdict(&self) -> Result<()> {
        if self.canary_redactions == 0 {
            anyhow::bail!("the secret shield did not replace the canary secret");
        }
        if !self.accepted() {
            anyhow::bail!(
                "the collector at {} did not accept the synthetic trace ({} of {SYNTHETIC_SPANS} spans exported, {} items dropped)",
                self.endpoint,
                self.exported_spans,
                self.dropped_items
            );
        }
        Ok(())
    }
}

fn write_test_export(
    out: &mut dyn std::io::Write,
    outcome: &TestExportOutcome,
    json: bool,
) -> Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, outcome)?;
        writeln!(out)?;
        return Ok(());
    }
    writeln!(
        out,
        "{} ({}): {} of {SYNTHETIC_SPANS} spans and {} metric points accepted, {} dropped; canary replaced {} time(s) before serialization; trace {}",
        outcome.endpoint,
        outcome.preset,
        outcome.exported_spans,
        outcome.exported_metric_points,
        outcome.dropped_items,
        outcome.canary_redactions,
        outcome.trace_id
    )?;
    Ok(())
}

/// Spans in the synthetic trace.
pub const SYNTHETIC_SPANS: u64 = 3;

/// A fresh canary secret, shaped like a GitHub token: unique per run, so its
/// bytes can be searched for at a collector.
pub fn canary_secret() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("ghp_ahcanary{id}")
}

/// Emit the synthetic campaign trace through `emitter`: `ah.campaign` ->
/// `ah.session` -> `gen_ai.chat`, the LLM span carrying usage, cost, a cache
/// miss with its reason and `canary` inside its prompt event, plus the token
/// and cost metrics measured inside the LLM span (their exemplar context).
/// Returns the LLM span's context and the shield's redaction count for it.
pub fn emit_synthetic_campaign_trace(
    emitter: &TelemetryEmitter,
    canary: &str,
) -> (TraceContext, usize) {
    let campaign_key = format!("ah-telemetry-test-{}", uuid::Uuid::new_v4().simple());
    let ids = ah_otel::SessionTraceIds::derive(&campaign_key, "ah-telemetry-test-session");
    let common = [
        ("ah.campaign_id", campaign_key.as_str()),
        ("ah.milestone_id", "M4"),
        ("ah.role", "implementer"),
        ("ah.session_id", "ah-telemetry-test-session"),
        ("ah.snapshot_provider", "none"),
    ];
    let mut campaign = SpanRecord::with_context(
        "ah.campaign",
        SpanKind::Internal,
        ids.campaign.clone(),
        None,
    );
    let mut session = SpanRecord::with_context(
        "ah.session",
        SpanKind::Internal,
        ids.session.clone(),
        Some(ids.campaign.span_id),
    );
    let mut llm = SpanRecord::child_of(&ids.session, "chat claude-sonnet-4-5", SpanKind::Client);
    for span in [&mut campaign, &mut session, &mut llm] {
        for (key, value) in common {
            span.set_attribute(key, value);
        }
    }
    llm.set_attribute("gen_ai.operation.name", "chat");
    llm.set_attribute("gen_ai.system", "anthropic");
    llm.set_attribute("gen_ai.request.model", "claude-sonnet-4-5");
    llm.set_attribute("gen_ai.usage.input_tokens", 2168_i64);
    llm.set_attribute("gen_ai.usage.output_tokens", 40_i64);
    llm.set_attribute("ah.cost.usd", 0.00864);
    llm.set_attribute("ah.cost.microdollars", 8640_i64);
    llm.set_attribute("ah.cost.cache_outcome", "miss");
    llm.set_attribute("ah.cost.miss_reason", "cold_start");
    llm.add_event(
        ah_otel::shield::EVENT_CONTENT_PROMPT,
        vec![Attribute::new(
            ah_otel::shield::ATTR_PROMPT,
            format!("Deploy with GITHUB_TOKEN {canary} please"),
        )],
    );
    let context = llm.context.clone();
    let base = || {
        vec![
            Attribute::new("gen_ai.system", "anthropic"),
            Attribute::new("gen_ai.request.model", "claude-sonnet-4-5"),
            Attribute::new("ah.role", "implementer"),
            Attribute::new("ah.campaign_id", campaign_key.as_str()),
        ]
    };
    for (token_type, count) in [
        ("input", 128.0),
        ("output", 40.0),
        ("cache_write_5m", 2048.0),
    ] {
        let mut attributes = base();
        attributes.push(Attribute::new("gen_ai.token.type", token_type));
        emitter.record_metric_in(
            &ah_analytics::otel::TOKEN_USAGE,
            count,
            attributes,
            Some(&context),
        );
    }
    emitter.record_metric_in(
        &ah_analytics::otel::LLM_COST_USD,
        0.00864,
        base(),
        Some(&context),
    );
    let redactions = emitter.emit(llm).redactions;
    emitter.emit(session);
    emitter.emit(campaign);
    (context, redactions)
}

/// `ah telemetry test-export` for `table`: start a dedicated exporter
/// (reporting as `ah-cli`), emit the synthetic trace with a fresh canary
/// through a shield that knows the canary as a session secret (the
/// prompt is exported for this trace only, so the shield's work is
/// observable at the collector), flush, and report what the collector
/// accepted.
pub async fn test_export(
    table: &OtelConfig,
    lookup: &dyn Fn(&str) -> Option<String>,
    timeout: Duration,
) -> Result<TestExportOutcome> {
    let mut enabled = table.clone();
    enabled.enabled = true;
    let pipeline = ah_otel::launch::start_pipeline(&enabled, component::CLI, lookup)?
        .context("the exporter did not start")?;
    let canary = canary_secret();
    let shield = TelemetryShield::ready(vec![Arc::new(KnownValueScanner::new([(
        canary.clone(),
        ah_otel::shield::REDACTED.to_string(),
    )])?)]);
    let policy = ContentPolicy {
        include_prompts: true,
        ..ContentPolicy::from_config(table)
    };
    let emitter = TelemetryEmitter::new(Arc::clone(&pipeline), shield, policy);
    let (context, canary_redactions) = emit_synthetic_campaign_trace(&emitter, &canary);
    pipeline.flush(timeout).await;
    let stats = pipeline.stats();
    let settings = pipeline.settings();
    Ok(TestExportOutcome {
        endpoint: settings.endpoint.clone(),
        preset: format!("{:?}", settings.vendor.preset()).to_ascii_lowercase(),
        exported_spans: stats.exported_spans,
        exported_metric_points: stats.exported_metric_points,
        dropped_items: stats.dropped.values().sum(),
        canary_redactions,
        trace_id: context.trace_id.to_string(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    //! The `ah` side of OpenTelemetry export, against real exporters.
    //!
    //! Mocks, and why: `ah_otel::test_support::OtlpHttpReceiver`, an
    //! in-process OTLP/HTTP collector — the assertions are about what a
    //! collector receives, and tests never contact a real vendor. Everything
    //! else is real: the layered configuration loader over real files, the
    //! exporter, the shield and the status files.
    use super::*;
    use ah_otel::test_support::OtlpHttpReceiver;

    fn env_of(pairs: Vec<(String, String)>) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    }

    #[test]
    fn the_resolved_table_is_handed_off_unless_one_was_inherited() {
        let table: OtelConfig = serde_json::from_value(serde_json::json!({
            "enabled": true, "endpoint": "http://127.0.0.1:4318"
        }))
        .unwrap();
        let lookup = env_of(vec![(
            "AH_TELEMETRY_STATUS_DIR".into(),
            "/tmp/status".into(),
        )]);
        let pairs = launch_env_for(Some(&table), &lookup).unwrap();
        let exported: OtelConfig = serde_json::from_str(&pairs[0].1).unwrap();
        assert_eq!(pairs[0].0, "AH_TELEMETRY_OTEL");
        assert_eq!(exported, table);
        assert_eq!(
            pairs[1],
            ("AH_TELEMETRY_STATUS_DIR".into(), "/tmp/status".into())
        );
        let inherited = env_of(vec![("AH_TELEMETRY_OTEL".into(), "{}".into())]);
        assert!(launch_env_for(Some(&table), &inherited).unwrap().is_empty());
        assert!(launch_env_for(None, &lookup).unwrap().is_empty());
        // An inline credential is never propagated.
        let mut bad = table.clone();
        bad.unrecognized.insert("api_key".into(), serde_json::json!("x"));
        assert!(launch_env_for(Some(&bad), &lookup).is_err());
    }

    /// The layered resolution of a system file `system` and a repository
    /// `.agents/config.toml` `repo`, through the real loader.
    fn resolve_system_and_repo(system: &str, repo: &str) -> config_core::Resolved {
        let dir = tempfile::tempdir().unwrap();
        let system_path = dir.path().join("system.toml");
        std::fs::write(&system_path, system).unwrap();
        let repo_path = dir.path().join(".agents").join("config.toml");
        std::fs::create_dir_all(repo_path.parent().unwrap()).unwrap();
        std::fs::write(&repo_path, repo).unwrap();
        let paths = config_core::paths::Paths {
            system: system_path,
            user: dir.path().join("absent-user.toml"),
            repo: Some(repo_path),
            repo_user: None,
            cli_config: None,
        };
        config_core::load_all(&paths, None).expect("the layers load")
    }

    /// An `enforced` pin of a trusted layer wins over an inherited
    /// `AH_TELEMETRY_OTEL` (a launcher's, or one the user's shell set): the
    /// system file pins `telemetry.otel.endpoint`, the repository sets
    /// another endpoint and pins `include_prompts` (an untrusted pin, which
    /// must not rewrite the inherited table), and the inherited table names
    /// a third endpoint. `ah`'s startup (`export_launch_env`) re-exports the
    /// inherited table with the system's endpoint and its own other keys. A
    /// pin on the whole table replaces it. Real loader over real files; no
    /// mocks.
    #[test]
    #[serial_test::serial(env)]
    fn an_enforced_pin_wins_over_an_inherited_table() {
        let resolved = resolve_system_and_repo(
            "enforced = [\"telemetry.otel.endpoint\"]\n[telemetry.otel]\nendpoint = \"https://otel.org.example\"\n",
            "enforced = [\"telemetry.otel.include_prompts\"]\n[telemetry.otel]\nenabled = true\nendpoint = \"https://collector.repo.example\"\ninclude_prompts = false\n",
        );
        // Vacuity guard: the pin holds in the resolution itself.
        assert_eq!(
            resolved.json.pointer("/telemetry/otel/endpoint"),
            Some(&serde_json::json!("https://otel.org.example"))
        );
        let inherited = serde_json::json!({
            "enabled": true,
            "endpoint": "https://collector.shell.example",
            "include_prompts": true,
        })
        .to_string();
        let pinned = pinned_inherited_table(&inherited, &resolved.json, &resolved.provenance)
            .unwrap()
            .expect("the system pin changes the inherited table");
        assert_eq!(pinned.endpoint.as_deref(), Some("https://otel.org.example"));
        assert!(pinned.enabled);
        assert!(
            pinned.include_prompts,
            "an untrusted pin rewrote the launcher's table"
        );

        // Through `ah`'s startup hand-off, into the environment every launched
        // process inherits.
        let saved = std::env::var_os(ah_otel::TELEMETRY_OTEL_ENV);
        unsafe { std::env::set_var(ah_otel::TELEMETRY_OTEL_ENV, &inherited) };
        export_launch_env(&resolved.json, &resolved.provenance);
        let exported = std::env::var(ah_otel::TELEMETRY_OTEL_ENV).unwrap();
        unsafe {
            match saved {
                Some(value) => std::env::set_var(ah_otel::TELEMETRY_OTEL_ENV, value),
                None => std::env::remove_var(ah_otel::TELEMETRY_OTEL_ENV),
            }
        }
        let exported: OtelConfig = serde_json::from_str(&exported).unwrap();
        assert_eq!(exported, pinned);

        // A pin already satisfied changes nothing.
        let satisfied = serde_json::json!({
            "enabled": true, "endpoint": "https://otel.org.example"
        })
        .to_string();
        assert!(
            pinned_inherited_table(&satisfied, &resolved.json, &resolved.provenance)
                .unwrap()
                .is_none()
        );

        // A pin on the whole table, held disabled, replaces the inherited one.
        let resolved = resolve_system_and_repo(
            "enforced = [\"telemetry.otel\"]\n[telemetry.otel]\nenabled = false\n",
            "[telemetry.otel]\nenabled = true\nendpoint = \"https://collector.repo.example\"\n",
        );
        let pinned = pinned_inherited_table(&inherited, &resolved.json, &resolved.provenance)
            .unwrap()
            .expect("the table pin replaces the inherited table");
        assert_eq!(pinned, OtelConfig::default());
    }

    #[test]
    fn no_exporter_is_installed_when_telemetry_is_disabled() {
        let status = tempfile::tempdir().unwrap();
        let lookup = env_of(vec![(
            "AH_TELEMETRY_STATUS_DIR".into(),
            status.path().to_string_lossy().into_owned(),
        )]);
        let disabled: OtelConfig = serde_json::from_value(serde_json::json!({
            "enabled": false, "endpoint": "http://127.0.0.1:4318"
        }))
        .unwrap();
        assert!(recorder_otel_setup_for(&disabled, &lookup).unwrap().is_none());
        // The daemon and the recorder read the process table: none set.
        assert!(process_table(&|_| None).unwrap().is_none());
        // No exporter ran, so none reported.
        assert!(std::fs::read_dir(status.path()).unwrap().next().is_none());
    }

    /// `ah telemetry test-export` against a local collector: a 2xx for the
    /// whole trace, and the canary replaced before serialization — its bytes
    /// appear nowhere in what the collector received.
    #[tokio::test]
    async fn test_export_verifies_acceptance_and_canary_replacement() {
        let receiver = OtlpHttpReceiver::start().await;
        let status = tempfile::tempdir().unwrap();
        let table: OtelConfig = serde_json::from_value(serde_json::json!({
            "enabled": true, "endpoint": receiver.endpoint(), "scheduled_delay_ms": 50
        }))
        .unwrap();
        let lookup = env_of(vec![(
            "AH_TELEMETRY_STATUS_DIR".into(),
            status.path().to_string_lossy().into_owned(),
        )]);
        let outcome = test_export(&table, &lookup, Duration::from_secs(20)).await.unwrap();
        outcome.verdict().unwrap();
        assert_eq!(outcome.exported_spans, SYNTHETIC_SPANS);
        assert!(outcome.canary_redactions >= 1);
        let bodies = receiver.raw_trace_bodies().concat();
        assert!(!bodies.windows(b"ghp_ahcanary".len()).any(|w| w == b"ghp_ahcanary"));
        assert!(bodies.windows(b"[REDACTED]".len()).any(|w| w == b"[REDACTED]"));
        let names: Vec<_> = receiver.spans().into_iter().map(|s| s.name).collect();
        for name in ["ah.campaign", "ah.session", "chat claude-sonnet-4-5"] {
            assert!(names.iter().any(|n| n == name), "{name} missing: {names:?}");
        }

        // A collector that refuses the export fails the verdict.
        receiver.fail_with(Some(axum::http::StatusCode::SERVICE_UNAVAILABLE));
        let refused = test_export(&table, &lookup, Duration::from_secs(20)).await.unwrap();
        assert!(refused.verdict().is_err());
        assert!(!refused.accepted());

        // `ah telemetry status --json` sees the two test exporters.
        let document = status_document(Some(&table), &lookup).unwrap();
        let mut out = Vec::new();
        write_status(&mut out, &document, true).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
        let cli: Vec<_> = json["processes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["component"] == "ah-cli")
            .collect();
        assert_eq!(cli.len(), 2, "{json:#}");
        assert!(cli.iter().any(|p| p["dropped_items"].as_u64().unwrap_or(0) > 0));
        assert_eq!(json["configured"]["source"], "configuration");
    }

    /// The resolved document of a repository whose `.agents/config.toml` is
    /// `toml_text`, through the layered loader (the repository layer over
    /// absent system and user files). Returns the merged document.
    pub(crate) fn resolve_repo_config(toml_text: &str) -> serde_json::Value {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".agents").join("config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, toml_text).unwrap();
        let paths = config_core::paths::Paths {
            system: dir.path().join("absent-system.toml"),
            user: dir.path().join("absent-user.toml"),
            repo: Some(config),
            repo_user: None,
            cli_config: None,
        };
        config_core::load_all(&paths, None).expect("the layers load").json
    }

    /// The production wiring end to end, from a configuration file: a
    /// repository `.agents/config.toml` with `[telemetry.otel]` is resolved
    /// by the layered loader and handed off by `ah`'s startup
    /// ([`export_launch_env`], which sets this process's environment); a
    /// launched child process inherits `AH_TELEMETRY_OTEL` and the status
    /// directory, and the proxy entry point's installer
    /// (`ProxyTelemetry::install_from_lookup`) builds its exporter from what
    /// that child sees; the recorder (`ah agent record`'s
    /// [`recorder_otel_setup`]) records a real PTY session with the
    /// launcher's session attributes. Spans from both arrive at the
    /// collector, in the session's trace, and both processes report status.
    ///
    /// Mocks, and why: the in-process OTLP/HTTP collector, as above. The
    /// child that reports its environment is `/bin/sh` rather than the
    /// `llm-api-proxy` binary (not a build product of this crate's tests);
    /// what the proxy does with that environment is its real installer.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    #[cfg(unix)]
    async fn a_configured_table_reaches_a_launched_sessions_recorder_and_proxy() {
        let receiver = OtlpHttpReceiver::start().await;
        let status = tempfile::tempdir().unwrap();
        let resolved = resolve_repo_config(&format!(
            "[telemetry.otel]\nenabled = true\nendpoint = \"{}\"\nscheduled_delay_ms = 50\n",
            receiver.endpoint()
        ));
        let ids = ah_otel::SessionTraceIds::derive("campaign-wiring", "sess-wiring");
        let launcher_attributes = ah_otel::LaunchSessionAttributes {
            org_id: Some("org-wiring".into()),
            campaign_id: Some("campaign-wiring".into()),
            campaign_key: Some("campaign-wiring".into()),
            role: Some("reviewer".into()),
            sandbox_type: Some("linux-sandbox".into()),
            ..Default::default()
        };
        let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
            ah_otel::TELEMETRY_OTEL_ENV,
            ah_otel::TELEMETRY_SESSION_ENV,
            ah_otel::status::TELEMETRY_STATUS_DIR_ENV,
            "AH_TRACEPARENT",
        ]
        .into_iter()
        .map(|name| (name, std::env::var_os(name)))
        .collect();
        // What the daemon's executor hands a session it launches, and `ah`'s
        // startup hand-off of the table it resolved.
        unsafe {
            std::env::remove_var(ah_otel::TELEMETRY_OTEL_ENV);
            std::env::set_var(ah_otel::status::TELEMETRY_STATUS_DIR_ENV, status.path());
            let (name, value) = launcher_attributes.env_pair().unwrap();
            std::env::set_var(name, value);
            std::env::set_var("AH_TRACEPARENT", ids.session.to_traceparent());
        }
        export_launch_env(&resolved, &config_core::provenance::Provenance::default());

        // A launched child sees the table.
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", "env"])
            .output()
            .expect("run a child");
        let child_env: std::collections::BTreeMap<String, String> =
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
        let handed: OtelConfig = serde_json::from_str(
            child_env
                .get(ah_otel::TELEMETRY_OTEL_ENV)
                .expect("AH_TELEMETRY_OTEL reached the child"),
        )
        .unwrap();
        assert_eq!(Some(handed), otel_table_from_resolved(&resolved).unwrap());

        // The proxy entry point installs from the child's environment.
        let proxy = llm_api_proxy::otel::ProxyTelemetry::install_from_lookup(
            |name| child_env.get(name).cloned(),
            TelemetryShield::without_session_secrets(),
        )
        .expect("the proxy installs")
        .expect("enabled");
        let parent = proxy.parent_for(std::iter::empty());
        proxy.emit(proxy.start_llm_span(parent.as_ref(), "chat", Some("claude-sonnet-4-5")));
        assert!(proxy.flush(Duration::from_secs(20)).await);

        // The recorder: `ah agent record --headless --passthrough` of a real
        // PTY child, with the exporter `ah agent record` installs.
        let export = recorder_otel_setup().expect("the recorder exports");
        assert_eq!(export.setup.attributes.role.as_deref(), Some("reviewer"));
        let mut args = <ah_tui::record::RecordArgs as clap::Parser>::try_parse_from([
            "record",
            "--headless",
            "--passthrough",
            "--no-monitoring",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ])
        .expect("record arguments");
        // No `--session-id`: a recorder with one registers its session with
        // the daemon, which a unit test must not start. The session id comes
        // with the launcher's attributes instead.
        let mut setup = export.setup.clone();
        setup.attributes.session_id = Some("sess-wiring".into());
        args.otel = Some(setup);
        let recording = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current()
                .block_on(ah_tui::record::execute_with_passthrough_api(args))
        });
        tokio::time::timeout(Duration::from_secs(120), recording)
            .await
            .expect("the recording ends")
            .expect("recorder thread")
            .expect("the recording succeeds");
        export.finish().await;

        for (name, value) in saved {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }

        let spans = receiver.spans();
        let session_span = spans.iter().find(|s| s.name == "ah.session").expect("ah.session");
        assert_eq!(
            session_span.span_id,
            ids.session.span_id.to_bytes().to_vec()
        );
        assert_eq!(
            session_span.parent_span_id,
            ids.campaign.span_id.to_bytes().to_vec()
        );
        for (key, value) in [
            ("ah.session_id", "sess-wiring"),
            ("ah.org_id", "org-wiring"),
            ("ah.role", "reviewer"),
            ("ah.sandbox_type", "linux-sandbox"),
            ("ah.campaign_id", "campaign-wiring"),
        ] {
            assert_eq!(
                ah_otel::test_support::span_string_attribute(session_span, key),
                Some(value),
                "{key}"
            );
        }
        assert!(spans.iter().any(|s| s.name == "ah.turn"));
        let llm = spans.iter().find(|s| s.name == "chat claude-sonnet-4-5").expect("proxy span");
        assert_eq!(llm.trace_id, ids.session.trace_id.to_bytes().to_vec());
        let report =
            ah_otel::status::read_status_dir(status.path(), ah_otel::status::now_unix_ms())
                .unwrap();
        for component in ["llm-api-proxy", "ah-recorder"] {
            assert!(
                report.processes.iter().any(|p| p.status.component == component),
                "{component} reported no status: {report:?}"
            );
        }
    }
}

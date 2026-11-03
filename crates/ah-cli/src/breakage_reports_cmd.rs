// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah breakage-reports status|enable|disable|preview|log`
//! (`specs/Breakage-Ingestion-API.md` § `ah breakage-reports`, milestone BI5b)
//! and the device daemon's breakage-report outbox.
//!
//! The command group lets the operator opt in to breakage reports, see what
//! would be sent, audit what was sent and opt out:
//!
//! - `status` resolves the `[breakage-reports]` keys through the same consent
//!   gate the daemon uses (`ah_breakage_report::client::ConsentGate`, over the
//!   configuration layers and the pinned keys) and names the reason reporting
//!   is off (`--json`: `reason`), plus the running daemon's outbox size;
//! - `enable` shows the versioned consent text, asks `[y/N]` (or takes
//!   `--yes`), registers an installation with the configured endpoint, writes
//!   the `0600` installation file with the consent receipt and sets
//!   `breakage-reports.enabled = true` in the user configuration. An
//!   administrator's pin of `enabled = false` refuses it before anything is
//!   written, with the message `ah daemon remote-tasks enable` uses;
//! - `disable` deletes the installation file (and, unless `--keep-log`, the
//!   local log) first, then asks the service to delete the installation, and
//!   sets `enabled = false`. Offline it still deletes the local state and
//!   says that the service-side installation was not deleted;
//! - `preview` prints, one per line, the exact bytes the daemon's sender will
//!   post (`GET /api/v1/breakage-reports/preview` on the running daemon; a
//!   daemon is never started for it, since a new daemon's outbox is empty);
//! - `log` prints the local log of sent and dropped reports.
//!
//! The installation token is never printed: `InstallationToken` has no
//! `Display` and a redacted `Debug`, and nothing here formats a record.

use std::collections::BTreeSet;
use std::io::{BufRead as _, IsTerminal as _};
use std::path::PathBuf;
use std::sync::Arc;

use ah_breakage_report::client::{
    CONSENT_TEXT, CONSENT_TEXT_VERSION, ConsentGate, ConsentReceipt, GateMode, HttpTransport,
    InstallationRecord, InstallationStore, KillSwitches, NotDeletedReason, OutboxService,
    ServiceDeletion, default_state_dir, opt_out, register_installation,
};
use ah_config_types::breakage_reports::{BreakageReportsLayer, SECTION};
use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::config::ConfigResult;

/// The dotted key `enable` and `disable` write.
pub const ENABLED_KEY: &str = "breakage-reports.enabled";

/// `ah breakage-reports`.
#[derive(Args, Clone, Debug)]
pub struct BreakageReportsArgs {
    #[command(subcommand)]
    pub command: BreakageReportsCommands,
}

/// The subcommands of `ah breakage-reports`.
#[derive(Subcommand, Clone, Debug)]
pub enum BreakageReportsCommands {
    /// Show whether reporting is on, why (config, enforcement, kill switch,
    /// consent), the endpoint and the outbox size
    Status,
    /// Show the consent text, ask for confirmation, register an installation
    /// and set breakage-reports.enabled
    Enable(EnableArgs),
    /// Set breakage-reports.enabled to false and delete the installation on
    /// the service and locally
    Disable(DisableArgs),
    /// Print the reports the outbox would send now, exactly
    Preview(PreviewArgs),
    /// Print the local log of sent and dropped reports
    Log,
}

/// `ah breakage-reports enable`.
#[derive(Args, Clone, Debug)]
pub struct EnableArgs {
    /// Accept the consent text non-interactively (enable)
    #[arg(long)]
    pub yes: bool,
}

/// `ah breakage-reports disable`.
#[derive(Args, Clone, Debug)]
pub struct DisableArgs {
    /// With disable: keep the local log (deleted by default together with
    /// the credential)
    #[arg(long)]
    pub keep_log: bool,
}

/// `ah breakage-reports preview`.
#[derive(Args, Clone, Debug)]
pub struct PreviewArgs {
    /// With preview: print an invented sample report
    #[arg(long)]
    pub example: bool,
}

impl BreakageReportsArgs {
    /// Run the subcommand; `json` is the global `--json`.
    pub async fn run(self, config: &ConfigResult, json: bool) -> Result<()> {
        let mut out = std::io::stdout();
        let mut err = std::io::stderr();
        match self.command {
            BreakageReportsCommands::Status => run_status(config, json, &mut out).await,
            BreakageReportsCommands::Enable(args) => {
                run_enable(config, args, json, &mut out, &mut err).await
            }
            BreakageReportsCommands::Disable(args) => {
                run_disable(config, args, json, &mut out).await
            }
            BreakageReportsCommands::Preview(args) => {
                run_preview(args, json, &mut out, &mut err).await
            }
            BreakageReportsCommands::Log => run_log(json, &mut out),
        }
    }
}

/// The consent gate over a resolved configuration: every layer's
/// `[breakage-reports]` section (lowest precedence first, each with its trust
/// tier), the pinned keys and this process's kill switches. The daemon and
/// this command build it the same way, so `status` explains what the daemon
/// decides.
pub fn gate_from_config(config: &ConfigResult) -> Result<ConsentGate> {
    let layers = config
        .effective
        .layers()
        .iter()
        .filter_map(|view| {
            BreakageReportsLayer::from_layer_document(view.scope.clone(), &view.document)
                .transpose()
        })
        .collect::<Result<Vec<_>, _>>()
        .context("reading the [breakage-reports] configuration")?;
    Ok(ConsentGate::new(
        &layers,
        &config.provenance.enforced,
        KillSwitches::from_process_env(),
    ))
}

/// Whether `breakage-reports.enabled` (or the whole section) is pinned.
fn enabled_is_pinned(enforced: &BTreeSet<String>) -> bool {
    enforced.contains(ENABLED_KEY) || enforced.contains(SECTION)
}

fn state_store() -> Result<InstallationStore> {
    default_state_dir().map(InstallationStore::new).ok_or_else(|| {
        anyhow!(
            "cannot locate the breakage reports state directory: neither XDG_STATE_HOME nor \
             HOME is set"
        )
    })
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn mode_spelling(mode: GateMode) -> (&'static str, Option<&'static str>) {
    match mode {
        GateMode::Send => ("on", None),
        GateMode::DryRun => ("dry_run", None),
        GateMode::Off(reason) => ("off", Some(reason.as_str())),
    }
}

/// A human sentence for each reason reporting is off.
fn off_reason_sentence(reason: &str) -> &'static str {
    match reason {
        "kill_switch" => "AH_DISABLE_BREAKAGE_REPORTS is set in this environment",
        "do_not_track" => "DO_NOT_TRACK is set in this environment",
        "enforced_off" => {
            "breakage-reports.enabled = false is enforced by system configuration (an \
             administrator's pin)"
        }
        "not_enabled" => "breakage-reports.enabled is not true in a trusted configuration scope",
        "no_consent" => "no consent was recorded; run `ah breakage-reports enable`",
        "consent_outdated" => {
            "the consent text changed since consent was given; run `ah breakage-reports enable`"
        }
        "no_endpoint" => "no breakage-reports.endpoint is configured",
        "invalid_endpoint" => {
            "breakage-reports.endpoint is not https:// (or http:// to a loopback address)"
        }
        "installation_revoked" => {
            "the service revoked this installation; run `ah breakage-reports enable` to \
             register a new one"
        }
        "installation_unknown" => {
            "the service no longer knows this installation; run `ah breakage-reports enable`"
        }
        "installation_credential_invalid" | "installation_credential_missing" => {
            "the local installation key was refused; run `ah breakage-reports enable`"
        }
        _ => "unknown reason",
    }
}

// ---------------------------------------------------------------------------
// The running daemon
// ---------------------------------------------------------------------------

/// A REST client of the running local daemon, holding a connection-bound GUI
/// token (revoked when `_control` closes, as `data_access_cmd`'s client).
struct DaemonClient {
    base: String,
    token: Zeroizing<String>,
    http: reqwest::Client,
    _control: ah_ipc::BoxedIpcStream,
}

impl DaemonClient {
    /// The running daemon's client, or `None` when no daemon runs. Never
    /// starts one.
    async fn connect_running() -> Result<Option<Self>> {
        let pid_file_path = crate::daemon::resolve_active_pid_file_path();
        let pid = match crate::daemon::read_pid_file_opt(&pid_file_path) {
            Ok(Some(pid)) if crate::daemon::is_pid_alive(pid.pid) => pid,
            _ => return Ok(None),
        };
        let Some(rest) = pid.rest.as_ref() else {
            return Ok(None);
        };
        let base = crate::daemon::local_rest_base_url_from_pid_endpoint(&pid_file_path, rest)?;
        let mut control = match ah_ipc::connect(&pid.control_sock).await {
            Ok(stream) => Box::new(stream) as ah_ipc::BoxedIpcStream,
            // It exited between the PID file and the dial: not running.
            Err(_) => return Ok(None),
        };
        let token = ah_server::rpc::client::request_ui_credential_on_stream(
            &mut control,
            ah_core::control_plane_wire::UI_CREDENTIAL_CONNECTION_GUI_TOKEN,
        )
        .await
        .map_err(|error| anyhow!("obtaining a UI credential from the daemon: {error}"))?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building the HTTP client")?;
        Ok(Some(Self {
            base: format!("{}/", base.trim_end_matches('/')),
            token: Zeroizing::new(token),
            http,
            _control: control,
        }))
    }

    /// `GET /api/v1/breakage-reports/preview`.
    async fn preview(&self) -> Result<Value> {
        let url = format!("{}api/v1/breakage-reports/preview", self.base);
        let response = self
            .http
            .get(&url)
            .header(
                "Authorization",
                format!("AhUiToken {}", self.token.as_str()),
            )
            .send()
            .await
            .context("calling the daemon's breakage-reports preview")?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let detail = body.get("detail").and_then(Value::as_str).unwrap_or("no detail");
            bail!("the daemon answered {status} to the breakage-reports preview: {detail}");
        }
        Ok(body)
    }
}

/// The coordinates a capture wrapper on the host reports breakage with
/// (Account Limits Dashboard AL22; `llm_api_proxy::breakage_outbox`): the
/// running daemon's REST base URL and a GUI token bound to a control
/// connection this lease holds. The daemon revokes the token when the
/// connection closes, so it lives exactly as long as the launch holding the
/// lease. Clones share the one connection.
#[derive(Clone)]
pub struct BreakageOutboxLease {
    base_url: String,
    token: Arc<Zeroizing<String>>,
    /// The control connection the token is bound to; `None` only in tests
    /// ([`BreakageOutboxLease::fixture`]), which hold no daemon.
    _control: Option<Arc<std::sync::Mutex<ah_ipc::BoxedIpcStream>>>,
}

impl std::fmt::Debug for BreakageOutboxLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BreakageOutboxLease")
            .field("base_url", &self.base_url)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl BreakageOutboxLease {
    /// A lease of `base_url` and `token` bound to no control connection, for
    /// tests of what a launch hands its wrapper or its proxy session.
    #[cfg(test)]
    pub(crate) fn fixture(base_url: &str, token: &str) -> Self {
        Self {
            base_url: base_url.to_string(),
            token: Arc::new(Zeroizing::new(token.to_string())),
            _control: None,
        }
    }

    /// The wrapper's environment: the outbox URL and the token
    /// (`AH_BREAKAGE_OUTBOX_URL`, `AH_BREAKAGE_OUTBOX_TOKEN`). The wrapper
    /// removes both from its agent's environment.
    pub fn wrapper_env(&self) -> Vec<(&'static str, String)> {
        use llm_api_proxy::breakage_outbox::{BREAKAGE_OUTBOX_TOKEN_ENV, BREAKAGE_OUTBOX_URL_ENV};
        vec![
            (BREAKAGE_OUTBOX_URL_ENV, self.base_url.clone()),
            (BREAKAGE_OUTBOX_TOKEN_ENV, self.token.as_str().to_string()),
        ]
    }

    /// The same pair for a prepared session of the long-running proxy
    /// (`/prepare-session`'s `session_account_binding.breakage_outbox`,
    /// milestone AL26). The lease stays with the launch, so the daemon
    /// revokes the token when the launch ends and the session's reporter
    /// stops.
    pub fn coordinates(&self) -> llm_api_proxy::breakage_outbox::BreakageOutboxCoordinates {
        llm_api_proxy::breakage_outbox::BreakageOutboxCoordinates {
            base_url: self.base_url.clone(),
            token: self.token.as_str().to_string(),
        }
    }
}

/// The lease of a launch whose capture wrapper runs on the host, when
/// reporting is on (the consent gate, as the daemon decides it: sending or
/// dry-run) and a daemon runs. `None` otherwise: no daemon is started for
/// it, and a wrapper without the coordinates builds no breakage event.
pub async fn breakage_outbox_lease_for_launch() -> Option<BreakageOutboxLease> {
    let config = crate::config::load_config(None, None, None).ok()?;
    let gate = gate_from_config(&config).ok()?;
    let record = state_store().ok().and_then(|store| store.load().ok().flatten());
    if let GateMode::Off(_) = gate.decide(record.as_ref().map(|record| &record.consent)).mode() {
        return None;
    }
    let client = DaemonClient::connect_running().await.ok().flatten()?;
    Some(BreakageOutboxLease {
        base_url: client.base.trim_end_matches('/').to_string(),
        token: Arc::new(client.token),
        _control: Some(Arc::new(std::sync::Mutex::new(client._control))),
    })
}

/// The running daemon's preview, `None` when no daemon runs.
async fn daemon_preview() -> Result<Option<Value>> {
    match DaemonClient::connect_running().await? {
        Some(client) => client.preview().await.map(Some),
        None => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// status
// ---------------------------------------------------------------------------

async fn run_status(
    config: &ConfigResult,
    json: bool,
    out: &mut impl std::io::Write,
) -> Result<()> {
    let gate = gate_from_config(config)?;
    let store = state_store()?;
    let (record, record_error) = match store.load() {
        Ok(record) => (record, None),
        Err(error) => (None, Some(error.to_string())),
    };
    let decision = gate.decide(record.as_ref().map(|record| &record.consent));
    let resolved = decision.resolved();
    let (state, mut reason) = mode_spelling(decision.mode());
    let stopped = record.as_ref().and_then(|record| record.stopped);
    let state = match (state, stopped) {
        ("on", Some(stop)) => {
            reason = Some(stop.as_str());
            "stopped"
        }
        (state, _) => state,
    };
    let kill = KillSwitches::from_process_env();
    // The outbox lives in the daemon; a failure to reach it is reported, not
    // fatal.
    let (daemon, daemon_error) = match daemon_preview().await {
        Ok(preview) => (preview, None),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    let unsent = daemon
        .as_ref()
        .and_then(|preview| preview.get("reports"))
        .and_then(Value::as_array)
        .map(Vec::len);
    let open_keys = daemon.as_ref().and_then(|preview| preview.get("open_keys")).cloned();

    if json {
        let body = json!({
            "state": state,
            "reason": reason,
            "enabled": resolved.enabled,
            "enabled_enforced": resolved.enabled_enforced,
            "dry_run": resolved.dry_run,
            "endpoint": resolved.endpoint,
            "subsystems": resolved.subsystems,
            "kill_switch": kill.disabled(),
            "do_not_track": kill.do_not_track(),
            "consent": record.as_ref().map(|record| json!({
                "text_version": record.consent.text_version(),
                "date": record.consent.date(),
                "current": record.consent.is_current(),
            })),
            "consent_text_version": CONSENT_TEXT_VERSION,
            "installation": record.is_some(),
            "installation_error": record_error,
            "stopped": stopped.map(|stop| stop.as_str()),
            "state_dir": store.dir(),
            "daemon": {
                "reachable": daemon.is_some(),
                "unsent": unsent,
                "open_keys": open_keys,
                "error": daemon_error,
            },
        });
        writeln!(out, "{}", serde_json::to_string_pretty(&body)?)?;
        return Ok(());
    }

    let headline = match state {
        "on" => "Breakage reporting is on.".to_string(),
        "dry_run" => "Breakage reporting is in dry-run: reports are built and logged, never sent."
            .to_string(),
        _ => format!(
            "Breakage reporting is {}: {}.",
            if state == "stopped" { "stopped" } else { "off" },
            off_reason_sentence(reason.unwrap_or_default())
        ),
    };
    writeln!(out, "{headline}")?;
    writeln!(
        out,
        "  enabled:   {}{}",
        resolved.enabled,
        if resolved.enabled_enforced {
            " (enforced by system configuration)"
        } else {
            ""
        }
    )?;
    writeln!(out, "  dry-run:   {}", resolved.dry_run)?;
    writeln!(
        out,
        "  endpoint:  {}",
        resolved.endpoint.as_deref().unwrap_or("(none configured)")
    )?;
    match &resolved.subsystems {
        None => writeln!(out, "  subsystems: all registered")?,
        Some(list) => writeln!(out, "  subsystems: {}", list.join(", "))?,
    }
    match &record {
        Some(record) => writeln!(
            out,
            "  consent:   text version {} given on {}{}",
            record.consent.text_version(),
            record.consent.date(),
            if record.consent.is_current() {
                ""
            } else {
                " (outdated)"
            }
        )?,
        None => writeln!(out, "  consent:   none recorded")?,
    }
    if let Some(error) = &record_error {
        writeln!(out, "  installation file: {error}")?;
    }
    match (unsent, &daemon_error) {
        (Some(unsent), _) => writeln!(out, "  outbox:    {unsent} report(s) waiting to be sent")?,
        (None, Some(error)) => {
            writeln!(out, "  outbox:    the daemon could not be asked ({error})")?
        }
        (None, None) => writeln!(
            out,
            "  outbox:    no daemon is running, so nothing is queued"
        )?,
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// enable
// ---------------------------------------------------------------------------

/// Ask for consent on the terminal. `Ok(false)` is a "no".
fn confirm_on_terminal(err: &mut impl std::io::Write) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!(
            "refusing to enable breakage reports without confirmation: stdin is not a \
             terminal; pass --yes to accept the consent text above"
        );
    }
    write!(err, "[y/N] ")?;
    err.flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes" | "YES"))
}

async fn run_enable(
    config: &ConfigResult,
    args: EnableArgs,
    json: bool,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> Result<()> {
    let gate = gate_from_config(config)?;
    let decision = gate.decide(None);
    let resolved = decision.resolved();
    let pinned = enabled_is_pinned(&config.provenance.enforced);
    // An enforced value is an administrator's decision about this host:
    // refused before the consent text, the registration or any write, so no
    // receipt is recorded for a reporting that cannot happen.
    if pinned && !resolved.enabled {
        bail!("cannot change '{ENABLED_KEY}': it is enforced by system configuration");
    }
    let Some(endpoints) = decision.endpoints().cloned() else {
        bail!(
            "no usable breakage-reports.endpoint is configured in a trusted scope (the user or \
             system configuration); an https:// endpoint, or http:// to a loopback address, is \
             required to register an installation"
        );
    };

    // The consent text goes to stderr in --json mode, so stdout stays one
    // JSON document.
    if json {
        writeln!(err, "{CONSENT_TEXT}")?;
    } else {
        writeln!(out, "{CONSENT_TEXT}")?;
    }
    let consented = if args.yes {
        true
    } else {
        confirm_on_terminal(err)?
    };
    if !consented {
        if json {
            writeln!(out, "{}", json!({ "enabled": false, "consented": false }))?;
        } else {
            writeln!(out, "Breakage reporting was not enabled.")?;
        }
        return Ok(());
    }

    let store = state_store()?;
    let consent = ConsentReceipt::now(now_unix())
        .ok_or_else(|| anyhow!("the system clock reads a date outside years 0000-9999"))?;
    // An installation that is still good is kept (a second `enable` must not
    // orphan it on the service); a stopped or unreadable one is replaced by
    // a new registration, which is how sending resumes after a revocation.
    let existing = store.load().ok().flatten().filter(|record| record.stopped.is_none());
    let (record, installation) = match existing {
        Some(record) => (InstallationRecord { consent, ..record }, "kept"),
        None => {
            let transport = HttpTransport::new().context("building the HTTP client")?;
            let token = register_installation(&transport, &endpoints)
                .await
                .context("registering an installation with the breakage ingest service")?;
            (
                InstallationRecord {
                    token,
                    consent,
                    stopped: None,
                },
                "registered",
            )
        }
    };
    store.save(&record).context("writing the installation file")?;

    let config_file = if pinned {
        // Enforced `true`: nothing to write.
        None
    } else {
        let target = config.paths.user.clone();
        config_core::writer::write_config_key(&target, ENABLED_KEY, toml::Value::Boolean(true))
            .with_context(|| format!("record {ENABLED_KEY} = true in {}", target.display()))?;
        Some(target)
    };

    if json {
        let body = json!({
            "enabled": true,
            "consented": true,
            "consent_text_version": CONSENT_TEXT_VERSION,
            "installation": installation,
            "state_dir": store.dir(),
            "config_file": config_file,
        });
        writeln!(out, "{}", serde_json::to_string_pretty(&body)?)?;
    } else {
        writeln!(
            out,
            "Breakage reporting is enabled (consent text version {CONSENT_TEXT_VERSION} recorded; \
             installation {installation})."
        )?;
        if let Some(path) = &config_file {
            writeln!(out, "Set {ENABLED_KEY} = true in {}.", path.display())?;
        }
        writeln!(
            out,
            "Run `ah breakage-reports preview` to see what would be sent and \
             `ah breakage-reports disable` to opt out."
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// disable
// ---------------------------------------------------------------------------

fn not_deleted_sentence(reason: NotDeletedReason) -> String {
    match reason {
        NotDeletedReason::NoCredential => "there was no local installation key".to_string(),
        NotDeletedReason::NoEndpoint => "no usable endpoint is configured".to_string(),
        NotDeletedReason::Unreachable => "the service could not be reached".to_string(),
        NotDeletedReason::Refused(status) => format!("the service answered HTTP {status}"),
    }
}

fn not_deleted_code(reason: NotDeletedReason) -> String {
    match reason {
        NotDeletedReason::NoCredential => "no_credential".to_string(),
        NotDeletedReason::NoEndpoint => "no_endpoint".to_string(),
        NotDeletedReason::Unreachable => "unreachable".to_string(),
        NotDeletedReason::Refused(status) => format!("http_{status}"),
    }
}

async fn run_disable(
    config: &ConfigResult,
    args: DisableArgs,
    json: bool,
    out: &mut impl std::io::Write,
) -> Result<()> {
    let store = state_store()?;
    // The endpoint is read even when the gate is off: opting out talks to the
    // trusted endpoint the installation was registered with. A configuration
    // that does not resolve still lets the local deletion happen.
    let endpoints = gate_from_config(config)
        .ok()
        .and_then(|gate| gate.decide(None).endpoints().cloned());
    let report = match HttpTransport::new() {
        Ok(transport) => opt_out(&store, &transport, endpoints.as_ref(), args.keep_log)
            .await
            .context("deleting the local breakage reports state")?,
        Err(_) => {
            // No HTTP client: the local half alone, as offline.
            let credential_removed = store.delete().context("deleting the installation file")?;
            if !args.keep_log {
                store.log().delete().context("deleting the local log")?;
            }
            ah_breakage_report::client::OptOutReport {
                credential_removed,
                log_removed: !args.keep_log,
                service: ServiceDeletion::NotDeleted(NotDeletedReason::Unreachable),
            }
        }
    };

    // An enforced value cannot be changed here; the local deletion above
    // already stopped any sending (no installation file, no consent).
    let config_file: Option<PathBuf> = if config.provenance.enforced.contains(ENABLED_KEY)
        || config.provenance.enforced.contains(SECTION)
    {
        None
    } else {
        let target = config.paths.user.clone();
        config_core::writer::write_config_key(&target, ENABLED_KEY, toml::Value::Boolean(false))
            .with_context(|| format!("record {ENABLED_KEY} = false in {}", target.display()))?;
        Some(target)
    };

    if json {
        let (service, not_deleted_reason) = match report.service {
            ServiceDeletion::Deleted => ("deleted", None),
            ServiceDeletion::NotDeleted(reason) => ("not_deleted", Some(not_deleted_code(reason))),
        };
        let body = json!({
            "enabled": false,
            "credential_removed": report.credential_removed,
            "log_removed": report.log_removed,
            "service": service,
            "service_not_deleted_reason": not_deleted_reason,
            "config_file": config_file,
        });
        writeln!(out, "{}", serde_json::to_string_pretty(&body)?)?;
        return Ok(());
    }
    writeln!(out, "Breakage reporting is disabled.")?;
    writeln!(
        out,
        "{}",
        match (report.credential_removed, report.log_removed) {
            (true, true) => "The local installation key and the local log were deleted.",
            (true, false) => "The local installation key was deleted; the local log was kept.",
            (false, true) => "There was no local installation key; the local log was deleted.",
            (false, false) => "There was no local installation key; the local log was kept.",
        }
    )?;
    match report.service {
        ServiceDeletion::Deleted => {
            writeln!(out, "The installation was deleted on the service.")?;
        }
        ServiceDeletion::NotDeleted(NotDeletedReason::NoCredential) => {}
        ServiceDeletion::NotDeleted(reason) => writeln!(
            out,
            "The service-side installation was not deleted ({}); the service removes it after \
             180 days without a report.",
            not_deleted_sentence(reason)
        )?,
    }
    if let Some(path) = &config_file {
        writeln!(out, "Set {ENABLED_KEY} = false in {}.", path.display())?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// preview and log
// ---------------------------------------------------------------------------

/// The spec's invented example report (§ Report contract v1, Example), in
/// the canonical serialization, dated the current hour and validated against
/// the system clock.
///
/// The spec's own example names a fixed hour (2026-10-23T14:00:00Z), which
/// the service refuses as `timestamp_out_of_range` once it is more than
/// 7 days old (§ Fields, `window_start`). The sample exists to be inspected
/// and, in the BI7 live checks, submitted as it is, so it carries the hour
/// it was printed in instead: every other member is the spec's.
fn example_report() -> Result<Vec<u8>> {
    example_report_at(ah_breakage_report::Clock::now_unix(
        &ah_breakage_report::SystemClock,
    ))
}

/// The sample of `ah breakage-reports preview --example` at `now_unix`: the
/// spec's example with `window_start` the start of the hour containing
/// `now_unix`, validated at `now_unix` as the service validates it on
/// arrival, in the canonical serialization. Public for the integration test
/// (`tests/breakage_reports_cli.rs`), which checks it at a fixed time.
pub fn example_report_at(now_unix: i64) -> Result<Vec<u8>> {
    let window_start =
        ah_breakage_report::format_window_start(ah_breakage_report::hour_start(now_unix))
            .ok_or_else(|| anyhow!("the current hour cannot be written as window_start"))?;
    let example = json!({
        "schema_version": 1,
        "subsystem": "account-limits",
        "provider": "anthropic",
        "collection_path": "provider_api",
        "surface": "anthropic.oauth_usage",
        "variant": "unknown",
        "error_class": "type_mismatch",
        "changed_fields": [
            { "path": "five_hour.utilization", "expected": "number", "observed": "string" },
            { "path": "limits[].resets_at", "expected": "string", "observed": "missing" }
        ],
        "client": { "app_version": "0.7.3", "component": "daemon", "os_family": "linux" },
        "window_start": window_start,
        "occurrences": 10
    });
    let bytes = serde_json::to_vec(&example)?;
    let validated = ah_breakage_report::validate_report_at(&bytes, now_unix)
        .map_err(|rejection| anyhow!("the example report is refused: {rejection}"))?;
    Ok(validated.to_json_bytes()?)
}

/// Write each report body on its own line, byte for byte.
fn write_report_lines(out: &mut impl std::io::Write, reports: &[Value]) -> Result<()> {
    for report in reports {
        if let Some(body) = report.as_str() {
            out.write_all(body.as_bytes())?;
            out.write_all(b"\n")?;
        }
    }
    Ok(())
}

async fn run_preview(
    args: PreviewArgs,
    json: bool,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> Result<()> {
    if args.example {
        let bytes = example_report()?;
        if json {
            let body = json!({ "example": true, "reports": [String::from_utf8(bytes)?] });
            writeln!(out, "{}", serde_json::to_string_pretty(&body)?)?;
        } else {
            writeln!(err, "An invented sample report (not from this outbox):")?;
            out.write_all(&bytes)?;
            out.write_all(b"\n")?;
        }
        return Ok(());
    }
    let preview = daemon_preview().await?;
    let reports = preview
        .as_ref()
        .and_then(|preview| preview.get("reports"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if json {
        let body = match &preview {
            Some(preview) => {
                let mut preview = preview.clone();
                if let Some(object) = preview.as_object_mut() {
                    object.insert("daemon_reachable".to_string(), Value::Bool(true));
                }
                preview
            }
            None => json!({ "daemon_reachable": false, "reports": [] }),
        };
        writeln!(out, "{}", serde_json::to_string_pretty(&body)?)?;
        return Ok(());
    }
    // stdout holds the report bytes only; the explanation goes to stderr.
    write_report_lines(out, &reports)?;
    match &preview {
        None => writeln!(err, "No daemon is running, so the outbox is empty.")?,
        Some(preview) => {
            let mode = preview.get("mode").and_then(Value::as_str).unwrap_or("off");
            let why = preview
                .get("off_reason")
                .and_then(Value::as_str)
                .map(|reason| format!(" ({})", off_reason_sentence(reason)))
                .unwrap_or_default();
            writeln!(
                err,
                "{} report(s) in the outbox; mode: {mode}{why}.",
                reports.len()
            )?;
        }
    }
    Ok(())
}

fn run_log(json: bool, out: &mut impl std::io::Write) -> Result<()> {
    let store = state_store()?;
    let lines = store.log().read_lines().context("reading the local log")?;
    if json {
        let entries: Vec<Value> =
            lines.iter().filter_map(|line| serde_json::from_str(line).ok()).collect();
        writeln!(out, "{}", serde_json::to_string_pretty(&entries)?)?;
    } else {
        for line in &lines {
            writeln!(out, "{line}")?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The device daemon's outbox
// ---------------------------------------------------------------------------

/// The device daemon's outbox service, or `None` (logged) when it cannot be
/// set up: no state directory, a version outside the report grammar. The
/// gate is rebuilt from the configuration files each time it is needed, and
/// fails closed.
pub fn daemon_outbox_service() -> Option<Arc<OutboxService>> {
    use ah_breakage_report::client::{Outbox, SystemTimer};
    use ah_breakage_report::{Component, OsFamily, ReportingClient};

    let store = default_state_dir().map(InstallationStore::new).or_else(|| {
        tracing::warn!("breakage reports: no state directory; the outbox is not started");
        None
    })?;
    let os_family = match std::env::consts::OS {
        "linux" => OsFamily::Linux,
        "macos" => OsFamily::Macos,
        "windows" => OsFamily::Windows,
        _ => OsFamily::Other,
    };
    let client = ReportingClient::new(env!("CARGO_PKG_VERSION"), Component::Daemon, os_family)
        .inspect_err(|_| {
            tracing::warn!(
                "breakage reports: this build's version is not a release version; the outbox \
                 is not started"
            );
        })
        .ok()?;
    let gate_source: ah_breakage_report::client::GateSource = Arc::new(|| {
        match crate::config::load_config(None, None, None) {
            Ok(config) => gate_from_config(&config).unwrap_or_else(|error| {
                tracing::warn!(error = %format!("{error:#}"), "breakage reports: configuration refused; not sending");
                OutboxService::closed_gate()
            }),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "breakage reports: configuration did not load; not sending");
                OutboxService::closed_gate()
            }
        }
    });
    let outbox = Outbox::new(client, Arc::new(SystemTimer));
    Some(Arc::new(OutboxService::new(outbox, store, gate_source)))
}

/// Start the daemon's sender loop over `service`. Returns the task, which the
/// daemon aborts when it stops.
pub fn spawn_daemon_sender(service: Arc<OutboxService>) -> Option<tokio::task::JoinHandle<()>> {
    use ah_breakage_report::client::{OsRandom, Sender, SystemTimer};

    let transport = HttpTransport::new()
        .inspect_err(|_| {
            tracing::warn!("breakage reports: no HTTP client; reports are not sent");
        })
        .ok()?;
    let sender = Sender::new(
        transport,
        service.store().clone(),
        Arc::new(SystemTimer),
        Box::new(OsRandom),
    );
    Some(tokio::spawn(async move {
        service
            .run_sender(sender, |summary| {
                // Counts only: no report content reaches the log.
                if summary.requests > 0 || summary.dry_run > 0 || summary.dropped > 0 {
                    tracing::info!(
                        target: "ah_breakage_reports",
                        delivered = summary.delivered,
                        dropped = summary.dropped,
                        dry_run = summary.dry_run,
                        requests = summary.requests,
                        stopped = summary.stopped.map(|reason| reason.as_str()),
                        withdrawn = summary.withdrawn,
                        "breakage reports cycle"
                    );
                }
            })
            .await;
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn the_example_is_a_valid_report() {
        let bytes = example_report().expect("valid");
        assert!(bytes.starts_with(b"{\"schema_version\":1,"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn report_lines_are_the_exact_bytes() {
        let body = r#"{"schema_version":1,"subsystem":"account-limits"}"#;
        let mut out = Vec::new();
        write_report_lines(&mut out, &[Value::String(body.to_string())]).expect("writes");
        assert_eq!(out, format!("{body}\n").into_bytes());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn every_off_reason_has_a_sentence() {
        for reason in [
            "kill_switch",
            "do_not_track",
            "enforced_off",
            "not_enabled",
            "no_consent",
            "consent_outdated",
            "no_endpoint",
            "invalid_endpoint",
        ] {
            assert_ne!(off_reason_sentence(reason), "unknown reason", "{reason}");
        }
    }
}

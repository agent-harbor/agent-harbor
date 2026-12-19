// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session import --upload`: bulk and incremental import of this host's
//! native agent sessions into a central server (`specs/Fleet-Session-Archive.md`
//! §3, FSA6).
//!
//! A run:
//!
//! 1. resolves the server and its credential ([`credentials`]);
//! 2. discovers the native stores as the dry-run audit does
//!    (`crate::session_file_audit`, `specs/Federated-Session-Search.md` §4),
//!    leaving out what §3 "Exclusions" leaves out: files written within the
//!    last 60 seconds, Agent Harbor's own agent homes
//!    (`$AH_HOME/agents/<agent>/`), paths `[import] exclude` names, and, after
//!    conversion, Agent Harbor's own test sessions
//!    (`ah_agents::session_pollution`) and sessions the recorder listed in its
//!    ledger (`ah_agents::recorded_native_sessions`; a transcript followed for
//!    an in-place resume is not listed there, so it is imported); the
//!    sub-agents and forks of a listed session are imported, naming the
//!    session that recorded it as their parent (`parent_session_id`);
//! 3. skips, without a request, a session whose per-file state ([`state`])
//!    says the server holds it as it is now, and, without converting it, a
//!    session an earlier run excluded after converting it as it is now;
//! 4. converts every other session (`crate::session_import`), registers it and
//!    uploads what the server lacks ([`engine`]), at a bounded rate and
//!    concurrency, at a lowered IO and CPU priority ([`throttle`]), and
//!    finalizes it, except a session that only grew while its file changed
//!    within [`GROWTH_FINALIZE_QUIET_PERIOD`], whose finalize waits for a
//!    later run (§3 "Finalize of a grown session");
//! 5. records each session's state as it goes, so a killed run resumes where
//!    it stopped; a session whose conversion an earlier run never finished
//!    (release builds abort on a converter panic, and a conversion over
//!    `[import] conversion-time-limit-secs` is abandoned) is skipped until its
//!    file changes or `--all` retries it.
//!
//! The scope is every session whose file changed since the last run that
//! completed (less a margin for the quiet period), plus every session whose
//! upload failed in an earlier run and every session whose recording the
//! state records as not finalized, or every session with `--all`, or those
//! changed since `--since`. A session file named on the command line is
//! imported alone. The run logs what it plans per store and, at least once a
//! minute, its progress.

pub mod count;
pub(crate) mod credentials;
pub mod engine;
pub mod pacing;
pub(crate) mod state;
pub(crate) mod throttle;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use ah_agents::recorded_native_sessions::{self, RecordedNativeSessions};
use ah_agents::session_pollution::{PollutionFacts, PollutionRoots};
use ah_config_types::import::ImportConfig;
use ah_rest_api_contract::{SessionImportAction, SessionImportResponse};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use clap::ValueEnum as _;
use futures_util::StreamExt as _;
use serde::Serialize;
use tokio::sync::Mutex;

use self::credentials::{CredentialKind, EnrollmentDaemon, ImportTarget};
pub use self::engine::{
    NoHooks, UploadError, UploadHooks, UploadOptions, UploadOutcome, upload_converted_session,
};
use self::state::{ExcludedState, FileState, Fingerprint, ImportState, StateKey, Unfinalized};
use self::throttle::RateLimiter;
use crate::rest_cli::{print_json, write_stdout};
use crate::session_file_audit::discovery::{self, PlanContext, QUIET_PERIOD, StoreLocations};
use crate::session_file_cmd::SessionFileAgent;
use crate::session_import::{
    CONVERTER_VERSION, ConvertedSession, EmptySession, convert_planned_session,
};

/// The schema name of the `--json` report.
pub const REPORT_SCHEMA: &str = "ah.session-import-upload.v1";

/// How far before the last completed run's start a default run looks: the
/// quiet period that run applied, and a minute of clock slack.
const CUTOFF_MARGIN: Duration = Duration::from_secs(QUIET_PERIOD.as_secs() + 60);

/// How long a grown session's native file must have been left unchanged
/// before the import finalizes its recording (Fleet-Session-Archive.md §3,
/// "Finalize of a grown session"; design choice: session-search-mgr,
/// 2026-12-05, at agent-upgrades' request, for hub load). Each finalize
/// schedules a rebuild of the session's whole index entry on the server, and
/// a session still being written would otherwise be finalized again by every
/// hourly run.
pub const GROWTH_FINALIZE_QUIET_PERIOD: Duration = Duration::from_secs(6 * 60 * 60);

/// How often a run logs its progress while it converts and uploads.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(60);

/// The environment variable of the import's fault injection, for the tests of
/// a killed run: `abort-after-appends:<n>` aborts the process (as a `SIGKILL`
/// would end it, with nothing flushed) once `n` appends were acknowledged;
/// `stall-conversion:<text>` makes the conversion of every session whose path
/// contains `<text>` wait forever, for the tests of the conversion time
/// limit. Inert unless set.
pub const FAULT_ENV: &str = "AH_SESSION_IMPORT_FAULT";

/// What `ah session import --upload` was asked to do.
#[derive(Debug, Clone, Default)]
pub struct UploadArgs {
    /// Import this session file alone instead of discovering the stores.
    pub session_file: Option<PathBuf>,
    /// The format of `session_file` (detected when `None`).
    pub agent: Option<SessionFileAgent>,
    /// `--server`: overrides `[import] server`.
    pub server: Option<String>,
    /// Every session, not only those changed since the last completed run.
    pub all: bool,
    /// Only sessions changed at or after this time.
    pub since: Option<DateTime<Utc>>,
    /// Only these formats (default: every format).
    pub agents: Vec<SessionFileAgent>,
    /// Report what would be uploaded; contact no server and write nothing.
    pub dry_run: bool,
}

/// Parse `--since`: an RFC 3339 time, or a date (midnight UTC).
///
/// # Errors
///
/// When it is neither.
pub fn parse_since(value: &str) -> Result<DateTime<Utc>, String> {
    if let Ok(time) = DateTime::parse_from_rfc3339(value) {
        return Ok(time.with_timezone(&Utc));
    }
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map(|date| date.and_time(chrono::NaiveTime::MIN).and_utc())
        .map_err(|_| format!("expected an RFC 3339 time or a YYYY-MM-DD date, got {value:?}"))
}

/// What happened to one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionAction {
    /// Registered for the first time and uploaded.
    Created,
    /// Grown; its new frames were uploaded.
    Appended,
    /// Rewritten (or converted by a newer converter); uploaded again in full.
    Reimported,
    /// An upload a killed run left unfinished was completed.
    Resumed,
    /// The server holds it as it is.
    Unchanged,
    /// `--dry-run`: it would be uploaded.
    WouldUpload,
    /// `--dry-run` only: the per-file state records the session's finalize
    /// as deferred, so the server holds every frame the import uploaded and
    /// its recording is not finalized. The result's `detail` says what a real
    /// run would do: nothing (no detail), upload new frames (`changed`), or
    /// finalize it (`finalize`). A real run reports it `appended` or
    /// `unchanged` with `finalize_deferred`. It is the dry-run counterpart of
    /// `--count`'s `growing`, so a census never takes it for missing from the
    /// hub (Fleet-Session-Archive.md §3, "Bulk import").
    Growing,
    /// Left out by an exclusion of §3.
    Excluded,
    /// The converter refused it: no conversation and records the agent is
    /// not known to write (not a session file), or a conversion that never
    /// finished. A session with nothing to import is [`Self::Excluded`] as
    /// `empty` instead.
    Unconvertible,
    /// The server refused it, or could not be reached.
    Failed,
}

/// The result of one session.
#[derive(Debug, Clone, Serialize)]
pub struct SessionResult {
    pub agent: SessionFileAgent,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    pub action: SessionAction,
    /// The server's session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub frames_uploaded: u64,
    pub bytes_uploaded: u64,
    /// The server's high-water mark before this run's frames.
    pub acknowledged_before: u64,
    /// Uploads a later registration superseded and that were redone.
    pub stale_generation_retries: u32,
    /// Its recording is left unfinalized: the session grew and its file
    /// changed within [`GROWTH_FINALIZE_QUIET_PERIOD`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub finalize_deferred: bool,
    /// Why it was excluded, or what failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The report of one run (`--json`, schema [`REPORT_SCHEMA`]).
#[derive(Debug, Clone, Serialize)]
pub struct UploadReport {
    pub schema: &'static str,
    /// The server, when one was resolved (a `--dry-run` may have none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    pub dry_run: bool,
    /// The run uploaded nothing because `[import] upload = false`.
    pub upload_disabled: bool,
    /// Sessions considered changed since this time (`None`: all).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_since: Option<DateTime<Utc>>,
    /// Sessions per action.
    pub actions: BTreeMap<SessionAction, u64>,
    /// Exclusions per reason.
    pub excluded: BTreeMap<String, u64>,
    /// Files discovery left out, per reason (`active`, `duplicate-copy`,
    /// `agent-harbor-home`, `excluded-by-config`, `unchanged-since-cutoff`,
    /// …); none of them is read.
    pub left_out: BTreeMap<String, u64>,
    pub frames_uploaded: u64,
    pub bytes_uploaded: u64,
    /// Sessions whose recording the run left unfinalized because their
    /// finalize waits for the file to be quiet.
    pub finalize_deferred: u64,
    /// Sessions this run converted. A run over sources that have not changed
    /// since an earlier one converts none.
    pub converted: u64,
    pub sessions: Vec<SessionResult>,
}

impl UploadReport {
    fn new(server: Option<String>, dry_run: bool) -> Self {
        Self {
            schema: REPORT_SCHEMA,
            server,
            dry_run,
            upload_disabled: false,
            changed_since: None,
            actions: BTreeMap::new(),
            excluded: BTreeMap::new(),
            left_out: BTreeMap::new(),
            frames_uploaded: 0,
            bytes_uploaded: 0,
            finalize_deferred: 0,
            converted: 0,
            sessions: Vec::new(),
        }
    }

    fn add(&mut self, result: SessionResult) {
        *self.actions.entry(result.action).or_default() += 1;
        if result.action == SessionAction::Excluded {
            let reason = result.detail.clone().unwrap_or_default();
            *self.excluded.entry(reason).or_default() += 1;
        }
        self.frames_uploaded += result.frames_uploaded;
        self.bytes_uploaded += result.bytes_uploaded;
        self.finalize_deferred += u64::from(result.finalize_deferred);
        self.sessions.push(result);
    }

    fn leave_out(&mut self, reason: impl Into<String>, count: u64) {
        if count > 0 {
            *self.left_out.entry(reason.into()).or_default() += count;
        }
    }

    /// Sessions whose upload failed.
    pub fn failed(&self) -> u64 {
        self.actions.get(&SessionAction::Failed).copied().unwrap_or_default()
    }
}

/// One session to import.
#[derive(Debug, Clone)]
struct Job {
    agent: SessionFileAgent,
    path: PathBuf,
    store_session_id: Option<String>,
    store_cwd: Option<String>,
}

impl Job {
    /// Whether the job's file is a store holding many sessions (SQLite).
    fn in_store(&self) -> bool {
        self.store_session_id.is_some()
            || self.path.extension().is_some_and(|extension| extension == "db")
    }

    fn key(&self) -> StateKey {
        StateKey {
            agent: self.agent.as_str().to_string(),
            path: self.path.clone(),
            store_session_id: self.store_session_id.clone(),
        }
    }

    fn result(&self, action: SessionAction, detail: Option<String>) -> SessionResult {
        SessionResult {
            agent: self.agent,
            path: self.path.clone(),
            store_session_id: self.store_session_id.clone(),
            native_session_id: None,
            action,
            session_id: None,
            frames_uploaded: 0,
            bytes_uploaded: 0,
            acknowledged_before: 0,
            stale_generation_retries: 0,
            finalize_deferred: false,
            detail,
        }
    }
}

/// Run `ah session import --upload` and print its report.
///
/// # Errors
///
/// When the server or its credential cannot be resolved, the state cannot be
/// opened, or a session's upload failed (after the report is printed).
pub async fn run(args: UploadArgs, json: bool) -> Result<()> {
    let report = run_upload(args).await?;
    if json {
        print_json(&report)?;
    } else {
        write_stdout(format_report(&report))?;
    }
    let failed = report.failed();
    if failed > 0 {
        bail!("{failed} session(s) failed to upload");
    }
    Ok(())
}

/// Run the import and return its report (see the module documentation).
///
/// # Errors
///
/// As [`run`], except that failed sessions are in the report.
pub async fn run_upload(args: UploadArgs) -> Result<UploadReport> {
    run_upload_inner(args, false).await
}

/// Run a third-party session import triggered by onboarding completion.
///
/// Imports all existing sessions for `agents` (returning an empty report
/// immediately when `agents` is empty, without discovering or uploading).
/// When `local_server_url` is provided, targets that local single-user REST
/// server directly (using configured credentials if present, or an
/// unauthenticated loopback client otherwise, identified by this host's
/// device ID).
pub async fn run_upload_for_onboarding(
    local_server_url: Option<&str>,
    agents: Vec<SessionFileAgent>,
) -> Result<UploadReport> {
    if agents.is_empty() {
        return Ok(UploadReport::new(
            local_server_url.map(str::to_owned),
            false,
        ));
    }
    let args = UploadArgs {
        server: local_server_url.map(str::to_owned),
        all: true,
        agents,
        ..UploadArgs::default()
    };
    run_upload_inner(args, local_server_url.is_some()).await
}

async fn run_upload_inner(
    args: UploadArgs,
    allow_local_unauthenticated: bool,
) -> Result<UploadReport> {
    let config = crate::config::load_config(None, None, None).context("loading configuration")?;
    let import = ImportConfig::from_resolved(&config.resolved_json).map_err(|e| anyhow!(e))?;
    let server = args.server.clone().or_else(|| import.server.clone());
    let daemon = credentials::enrollment_daemon(&config.resolved_json)?;
    let access = crate::server_access::ServerAccessContext::from_config_result(&config);
    let ah_home = recorded_native_sessions::ah_home()
        .context("cannot determine the Agent Harbor home directory (set AH_HOME)")?;
    let state_root = ah_home.join("session-import");

    if !import.upload_enabled() && !args.dry_run {
        let mut report = UploadReport::new(None, false);
        report.upload_disabled = true;
        return Ok(report);
    }
    if import.low_priority() {
        throttle::lower_process_priority();
    }

    let (target, state) = if args.dry_run {
        let url = credentials::resolve_url(server.as_deref(), &access, &daemon).await.ok();
        let state = match &url {
            Some(url) => ImportState::read_only(&state_root, url)?,
            None => ImportState::read_only(&state_root, "")?,
        };
        (url.map(TargetOrUrl::Url), state)
    } else {
        let target = match credentials::resolve_target(server.as_deref(), &access, &daemon).await {
            Ok(target) => target,
            Err(err) if allow_local_unauthenticated => {
                let Some(url) = server.as_deref() else {
                    return Err(err);
                };
                let client = ah_rest_client::RestClient::from_url(
                    url,
                    ah_rest_client::AuthConfig::default(),
                )
                .with_context(|| format!("invalid local server URL {url}"))?;
                ImportTarget {
                    url: url.to_string(),
                    client,
                    credential: CredentialKind::Configured,
                }
            }
            Err(err) => return Err(err),
        };
        let state = ImportState::open(&state_root, &target.url)?;
        (Some(TargetOrUrl::Target(Box::new(target))), state)
    };
    let mut report = UploadReport::new(
        target.as_ref().map(|target| target.url().to_string()),
        args.dry_run,
    );

    let started_at = Utc::now();
    let cutoff = match (args.all, args.since, &args.session_file) {
        (_, _, Some(_)) | (true, _, _) => None,
        (false, Some(since), None) => Some(since),
        (false, None, None) => state
            .last_completed_run()
            .map(|last| last - chrono::Duration::from_std(CUTOFF_MARGIN).unwrap_or_default()),
    };
    report.changed_since = cutoff;

    // One `~` for the whole run, the audit's: the stores are discovered under
    // it and `[import] exclude` expands it, so an exclude names what
    // discovery finds.
    let locations = StoreLocations::of_invoking_user();
    let excludes = ExcludePatterns::new(
        import.exclude(),
        locations.as_ref().ok().map(|locations| locations.home.as_path()),
    )?;
    let agent_homes = std::fs::canonicalize(ah_home.join("agents")).ok();
    let jobs = match &args.session_file {
        Some(path) => vec![single_job(path, args.agent).await?],
        None => discover(&args, locations?, agent_homes.clone(), &mut report).await?,
    };
    let jobs = filter_jobs(
        jobs,
        &excludes,
        agent_homes.as_deref(),
        cutoff,
        &state,
        &mut report,
    );
    log_planned(&jobs);

    let ledger = match recorded_native_sessions::default_ledger_path() {
        Some(path) => RecordedNativeSessions::load(&path)
            .with_context(|| format!("reading the ledger {}", path.display()))?,
        None => RecordedNativeSessions::default(),
    };
    let device_id = if args.dry_run {
        None
    } else {
        crate::servers_proxy::this_device_id(&config)
            .map_err(|error| tracing::warn!("no device id for the import: {error:#}"))
            .ok()
    };
    let limiter = import.max_upload_bytes_per_second().map(RateLimiter::new);
    let context = RunContext {
        target: Mutex::new(target.and_then(TargetOrUrl::into_target).map(Arc::new)),
        daemon,
        state: Mutex::new(state),
        ledger,
        roots: PollutionRoots::for_current_host(),
        origin_host: crate::session_import::local_host_name(),
        device_id,
        limiter,
        dry_run: args.dry_run,
        retry_died: args.all || args.session_file.is_some(),
        conversion_time_limit: import.conversion_time_limit(),
        converted: AtomicU64::new(0),
        progress: Progress::new(jobs.len()),
        fault: FaultInjection::from_env(),
    };
    let concurrency = usize::try_from(import.concurrency()).unwrap_or(1).max(1);
    // A block of its own: the work borrows the context, which is taken apart
    // after it.
    let results = {
        let work = futures_util::stream::iter(jobs)
            .map(|job| {
                let context = &context;
                async move {
                    context.progress.begin(&job).await;
                    let result = process_job(context, job).await;
                    context.progress.end(&result).await;
                    result
                }
            })
            .buffer_unordered(concurrency)
            .collect::<Vec<SessionResult>>();
        tokio::pin!(work);
        // The progress line, at least once a minute while sessions are converted
        // and uploaded, so a slow store shows in the log while the run is on it.
        let mut ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + PROGRESS_INTERVAL,
            PROGRESS_INTERVAL,
        );
        loop {
            tokio::select! {
                results = &mut work => break results,
                _ = ticker.tick() => context.progress.log("in progress").await,
            }
        }
    };
    context.progress.log("done").await;
    report.converted = context.converted.load(Ordering::Relaxed);
    for result in results {
        report.add(result);
    }
    report
        .sessions
        .sort_by(|a, b| a.path.cmp(&b.path).then(a.store_session_id.cmp(&b.store_session_id)));

    let mut state = context.state.into_inner();
    if !args.dry_run && args.session_file.is_none() {
        // The next default run looks only at what changed since this one
        // started, and at the sessions this run could not upload or convert
        // in time (Fleet-Session-Archive.md §3 "Scope"). A failed upload
        // used to withhold the whole completion, so a server that was down
        // for one run made every later run a full one.
        for result in &report.sessions {
            if needs_retry(result) {
                state.put_retry(StateKey {
                    agent: result.agent.as_str().to_string(),
                    path: result.path.clone(),
                    store_session_id: result.store_session_id.clone(),
                })?;
            }
        }
        state.complete_run(started_at)?;
    }
    Ok(report)
}

/// Whether the next run retries `result` whatever its cutoff: its upload
/// failed, or its conversion was abandoned at the time limit (which the
/// conversion marker then counts, Fleet-Session-Archive.md §3 "Limits").
fn needs_retry(result: &SessionResult) -> bool {
    match result.action {
        SessionAction::Failed => true,
        SessionAction::Unconvertible => result
            .detail
            .as_deref()
            .is_some_and(|detail| detail.starts_with(CONVERSION_TIMED_OUT)),
        _ => false,
    }
}

/// The start of the detail of a conversion abandoned at the time limit.
const CONVERSION_TIMED_OUT: &str = "the conversion took longer than";

/// Log, at `info`, how many sessions the run plans per store: each SQLite
/// store, and each agent's session files.
fn log_planned(jobs: &[Job]) {
    let mut per_source: BTreeMap<(&'static str, Option<&Path>), u64> = BTreeMap::new();
    for job in jobs {
        let store = job.in_store().then_some(job.path.as_path());
        *per_source.entry((job.agent.as_str(), store)).or_default() += 1;
    }
    tracing::info!("session import: {} session(s) planned", jobs.len());
    for ((agent, store), count) in per_source {
        match store {
            Some(store) => tracing::info!(
                "session import: planned {count} {agent} session(s) in {}",
                store.display()
            ),
            None => tracing::info!("session import: planned {count} {agent} session file(s)"),
        }
    }
}

/// The run's progress, logged at `info` ([`PROGRESS_INTERVAL`]).
struct Progress {
    total: usize,
    state: Mutex<ProgressState>,
}

#[derive(Default)]
struct ProgressState {
    done: usize,
    actions: BTreeMap<SessionAction, u64>,
    /// The sessions being converted or uploaded now.
    current: std::collections::BTreeSet<String>,
}

impl Progress {
    fn new(total: usize) -> Self {
        Self {
            total,
            state: Mutex::new(ProgressState::default()),
        }
    }

    fn name(agent: SessionFileAgent, path: &Path, store_session_id: Option<&str>) -> String {
        match store_session_id {
            Some(id) => format!("{} {}#{id}", agent.as_str(), path.display()),
            None => format!("{} {}", agent.as_str(), path.display()),
        }
    }

    async fn begin(&self, job: &Job) {
        let name = Self::name(job.agent, &job.path, job.store_session_id.as_deref());
        self.state.lock().await.current.insert(name);
    }

    async fn end(&self, result: &SessionResult) {
        let name = Self::name(
            result.agent,
            &result.path,
            result.store_session_id.as_deref(),
        );
        let mut state = self.state.lock().await;
        state.current.remove(&name);
        state.done += 1;
        *state.actions.entry(result.action).or_default() += 1;
    }

    /// One line: sessions done of the total, per action, and those in hand.
    async fn log(&self, phase: &str) {
        let state = self.state.lock().await;
        let actions = state
            .actions
            .iter()
            .map(|(action, count)| {
                let action = serde_json::to_value(action)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_default();
                format!("{action} {count}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let current = state.current.iter().cloned().collect::<Vec<_>>().join("; ");
        if current.is_empty() {
            tracing::info!(
                "session import {phase}: {}/{} session(s) done ({actions})",
                state.done,
                self.total
            );
        } else {
            tracing::info!(
                "session import {phase}: {}/{} session(s) done ({actions}); now: {current}",
                state.done,
                self.total
            );
        }
    }
}

/// The resolved server: with a client, or (for `--dry-run`) only its URL.
enum TargetOrUrl {
    Target(Box<ImportTarget>),
    Url(String),
}

impl TargetOrUrl {
    fn url(&self) -> &str {
        match self {
            Self::Target(target) => &target.url,
            Self::Url(url) => url,
        }
    }

    fn into_target(self) -> Option<ImportTarget> {
        match self {
            Self::Target(target) => Some(*target),
            Self::Url(_) => None,
        }
    }
}

/// What every session of a run shares.
struct RunContext {
    /// `None` for `--dry-run`. Replaced once when the server refuses the
    /// configured credential and an enrollment connects to it.
    target: Mutex<Option<Arc<ImportTarget>>>,
    daemon: EnrollmentDaemon,
    state: Mutex<ImportState>,
    ledger: RecordedNativeSessions,
    roots: PollutionRoots,
    origin_host: String,
    device_id: Option<String>,
    limiter: Option<RateLimiter>,
    dry_run: bool,
    /// Convert again a session whose conversion an earlier run never
    /// finished (`--all`, or a session file named on the command line).
    retry_died: bool,
    /// `[import] conversion-time-limit-secs`; `None` is no limit.
    conversion_time_limit: Option<Duration>,
    /// Conversions this run started ([`UploadReport::converted`]).
    converted: AtomicU64,
    progress: Progress,
    fault: FaultInjection,
}

/// The job of a session file named on the command line.
async fn single_job(path: &Path, agent: Option<SessionFileAgent>) -> Result<Job> {
    if !path.is_file() {
        bail!("session file does not exist: {}", path.display());
    }
    let agent = match agent {
        Some(agent) => agent,
        None => crate::session_file_cmd::create_watcher(path, None).await?.1,
    };
    Ok(Job {
        agent,
        path: std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
        store_session_id: None,
        store_cwd: None,
    })
}

/// Discover the stores of `args.agents` (every format when empty) at
/// `locations` as the audit does, and count what discovery leaves out.
async fn discover(
    args: &UploadArgs,
    locations: StoreLocations,
    agent_homes: Option<PathBuf>,
    report: &mut UploadReport,
) -> Result<Vec<Job>> {
    let agents = if args.agents.is_empty() {
        SessionFileAgent::value_variants().to_vec()
    } else {
        let mut agents = args.agents.clone();
        agents.sort();
        agents.dedup();
        agents
    };
    let plan = tokio::task::spawn_blocking(move || {
        let roots = PollutionRoots::for_current_host();
        let excluded_roots: Vec<PathBuf> = agent_homes.into_iter().collect();
        discovery::plan(
            &agents,
            &locations,
            &PlanContext {
                timeout_secs: 0,
                now: SystemTime::now(),
                roots: &roots,
                excluded_roots: &excluded_roots,
            },
        )
    })
    .await
    .context("the discovery task failed")?;
    for ((_, reason), count) in &plan.skipped {
        report.leave_out(reason.clone(), *count);
    }
    // Sessions discovery settled: empty ones, and stores it could not list.
    for settled in &plan.settled {
        let reason = match settled.audit.outcome {
            discovery::SessionOutcome::Empty => "empty",
            _ => "unreadable-store",
        };
        report.leave_out(reason, 1);
    }
    Ok(plan
        .jobs
        .into_iter()
        .map(|planned| Job {
            agent: planned.job.agent,
            path: planned.job.path,
            store_session_id: planned.job.sqlite_session_id,
            store_cwd: planned.job.store_cwd,
        })
        .collect())
}

/// Leave out the jobs `[import] exclude` names, those inside Agent Harbor's
/// agent homes, and those unchanged since `cutoff` that no earlier run left
/// to retry.
fn filter_jobs(
    jobs: Vec<Job>,
    excludes: &ExcludePatterns,
    agent_homes: Option<&Path>,
    cutoff: Option<DateTime<Utc>>,
    state: &ImportState,
    report: &mut UploadReport,
) -> Vec<Job> {
    let mut kept = Vec::with_capacity(jobs.len());
    for job in jobs {
        if excludes.matches(&job.path) {
            report.leave_out("excluded-by-config", 1);
            continue;
        }
        let canonical = std::fs::canonicalize(&job.path).unwrap_or_else(|_| job.path.clone());
        if agent_homes.is_some_and(|homes| canonical.starts_with(homes)) {
            report.leave_out("agent-harbor-home", 1);
            continue;
        }
        // A session whose upload failed in an earlier run is retried, and one
        // whose recording is not finalized is finalized, however old its
        // file is (a deferred finalize waits for the file to be old).
        let key = job.key();
        if let Some(cutoff) =
            cutoff.filter(|_| !state.needs_retry(&key) && !state.awaits_finalize(&key))
        {
            let modified = Fingerprint::of(&job.path, job.in_store())
                .and_then(|fingerprint| fingerprint.modified());
            if modified.is_some_and(|modified| modified < cutoff) {
                report.leave_out("unchanged-since-cutoff", 1);
                continue;
            }
        }
        kept.push(job);
    }
    kept
}

/// `[import] exclude`: paths (and what is under them) and glob patterns.
struct ExcludePatterns {
    prefixes: Vec<PathBuf>,
    globs: Vec<glob::Pattern>,
}

impl ExcludePatterns {
    /// `entries`, with a leading `~` expanded to `home`: the home the run
    /// discovers the stores under ([`StoreLocations::of_invoking_user`]).
    /// Without a home, `~` is left as written.
    fn new(entries: &[String], home: Option<&Path>) -> Result<Self> {
        let mut prefixes = Vec::new();
        let mut globs = Vec::new();
        for entry in entries {
            // `~/<rest>` is `<rest>` under `home`; whether it is a pattern
            // is decided by what the user wrote, not by the home, which may
            // hold a `[` or (verbatim, `\\?\`) a `?`.
            let (home, rest) = match (entry.strip_prefix("~/"), home) {
                (Some(rest), Some(home)) => (Some(home), rest),
                _ if entry == "~" => (Some(home.unwrap_or(Path::new(""))), ""),
                _ => (None, entry.as_str()),
            };
            if rest.contains(['*', '?', '[']) {
                let pattern = match home {
                    Some(home) => {
                        let home = home.to_string_lossy();
                        let separator = if home.ends_with(std::path::is_separator) {
                            ""
                        } else {
                            std::path::MAIN_SEPARATOR_STR
                        };
                        format!("{}{separator}{rest}", glob::Pattern::escape(&home))
                    }
                    None => rest.to_string(),
                };
                globs.push(
                    glob::Pattern::new(&pattern)
                        .with_context(|| format!("invalid [import] exclude pattern {entry:?}"))?,
                );
            } else {
                // Component by component: under a verbatim home, `join` would
                // keep the `/`s inside one component.
                let path = match home {
                    Some(home) => Path::new(rest)
                        .components()
                        .fold(home.to_path_buf(), |path, component| path.join(component)),
                    None => PathBuf::from(rest),
                };
                prefixes.push(std::fs::canonicalize(&path).unwrap_or(path));
            }
        }
        Ok(Self { prefixes, globs })
    }

    fn matches(&self, path: &Path) -> bool {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.prefixes
            .iter()
            .any(|prefix| path.starts_with(prefix) || canonical.starts_with(prefix))
            || self
                .globs
                .iter()
                .any(|glob| glob.matches_path(path) || glob.matches_path(&canonical))
    }
}

/// Import one session.
async fn process_job(context: &RunContext, job: Job) -> SessionResult {
    let fingerprint = Fingerprint::of(&job.path, job.in_store());
    // OpenCode's `storage/` sessions change in the message and part files
    // beside the session file, so its fingerprint proves nothing.
    let fingerprint_proves_unchanged = job.agent != SessionFileAgent::Opencode || job.in_store();
    let key = job.key();
    let prior = context.state.lock().await.get(&key).cloned();
    let quiet = file_is_quiet(fingerprint.as_ref(), Utc::now());
    if let (Some(prior), Some(fingerprint)) = (&prior, &fingerprint) {
        if settled(prior, quiet)
            && prior.fingerprint_proves_unchanged
            && prior.converter_version == CONVERTER_VERSION
            && prior.fingerprint.as_ref() == Some(fingerprint)
        {
            // Settled and unfinalized means deferred: a dry run reports it
            // `growing`, held as it is and not yet quiet (nothing to do).
            let mut result = job.result(held_action(context, prior), None);
            result.native_session_id = Some(prior.native_session_id.clone());
            result.session_id = Some(prior.session_id.clone());
            result.finalize_deferred = !prior.finalized;
            return result;
        }
    }
    // An earlier run converted this session as it is now and left it out:
    // the same verdict, without converting it again (Fleet-Session-Archive.md
    // §3, "Excluded sessions are remembered"). `--all` judges it again.
    if !context.retry_died && fingerprint_proves_unchanged {
        if let Some(fingerprint) = &fingerprint {
            let state = context.state.lock().await;
            if let Some(verdict) = state.excluded(&key).filter(|verdict| {
                verdict.converter_version == CONVERTER_VERSION
                    && verdict.fingerprint == *fingerprint
            }) {
                let mut result = job.result(SessionAction::Excluded, Some(verdict.reason.clone()));
                result.native_session_id = verdict.native_session_id.clone();
                return result;
            }
        }
    }
    // Records a verdict step 4 reached, for the next run.
    let job_ref = &job;
    let excluded = |reason: String, native_session_id: Option<String>| {
        let job = job_ref;
        let key = key.clone();
        let fingerprint = fingerprint.clone();
        async move {
            if let (false, true, Some(fingerprint)) =
                (context.dry_run, fingerprint_proves_unchanged, fingerprint)
            {
                let verdict = ExcludedState {
                    reason: reason.clone(),
                    native_session_id: native_session_id.clone(),
                    converter_version: CONVERTER_VERSION,
                    fingerprint,
                    updated_at: Utc::now(),
                };
                if let Err(error) = context.state.lock().await.put_excluded(key, verdict) {
                    tracing::warn!("could not record the import state: {error:#}");
                }
            }
            let mut result = job.result(SessionAction::Excluded, Some(reason));
            result.native_session_id = native_session_id;
            result
        }
    };
    if !job.in_store() && context.ledger.lists_path(&job.path) {
        return job.result(
            SessionAction::Excluded,
            Some("recorded-by-agent-harbor".to_string()),
        );
    }

    if !context.retry_died && context.state.lock().await.conversion_died(&key, &fingerprint) {
        return job.result(
            SessionAction::Unconvertible,
            Some(
                "an earlier run never finished converting it (the converter crashed, or the \
                 run was killed); it is retried when the file changes, or with --all"
                    .to_string(),
            ),
        );
    }
    context.state.lock().await.begin_conversion(&key, &fingerprint);
    context.converted.fetch_add(1, Ordering::Relaxed);
    let stalled = context.fault.stalls_conversion(&job.path);
    let conversion = async {
        if stalled {
            std::future::pending::<()>().await;
        }
        convert_planned_session(
            job.agent,
            &job.path,
            job.store_session_id.as_deref(),
            context.origin_host.clone(),
        )
        .await
    };
    let converted = match context.conversion_time_limit {
        Some(limit) => tokio::time::timeout(limit, conversion).await.ok(),
        None => Some(conversion.await),
    };
    let Some(converted) = converted else {
        // Abandoned. The marker stays: the conversion never returned, so the
        // next run tries it once more and later runs skip it until its file
        // changes (Fleet-Session-Archive.md §3, "Limits"). A conversion on a
        // blocking thread runs on until it returns or the process exits,
        // which `ah` bounds.
        let limit = context.conversion_time_limit.unwrap_or_default().as_secs();
        tracing::warn!(
            "session import: abandoned the conversion of {} {}{} after {limit} s",
            job.agent.as_str(),
            job.path.display(),
            job.store_session_id.as_deref().map(|id| format!("#{id}")).unwrap_or_default()
        );
        return job.result(
            SessionAction::Unconvertible,
            Some(format!("{CONVERSION_TIMED_OUT} {limit} s")),
        );
    };
    context.state.lock().await.end_conversion(&key);
    let converted = match converted {
        Ok(converted) => converted,
        // A session with nothing to import (Native-Session-Migration.md R2)
        // is no converter failure: it is excluded as `empty`, as the audit
        // and discovery count it.
        Err(error) if error.downcast_ref::<EmptySession>().is_some() => {
            return excluded("empty".to_string(), None).await;
        }
        // Test pollution is excluded whether or not it converts (§3
        // "Exclusions"): an early scenario-mock rollout, say, converts to no
        // conversation event, and is still a mock's. Its facts come from the
        // native records, since there is no conversion to read them from.
        Err(error) => {
            if let Some(pollution) =
                context.roots.classify(&unconverted_pollution_facts(&job).await)
            {
                return excluded(format!("test-pollution:{}", pollution.as_str()), None).await;
            }
            return job.result(SessionAction::Unconvertible, Some(first_line(&error)));
        }
    };
    let native_session_id = converted.provenance.native_session_id.clone();
    let with_id = |mut result: SessionResult| {
        result.native_session_id = Some(native_session_id.clone());
        result
    };

    if let Some(pollution) = context.roots.classify(&pollution_facts(&converted, &job)) {
        return excluded(
            format!("test-pollution:{}", pollution.as_str()),
            Some(native_session_id.clone()),
        )
        .await;
    }
    if context.ledger.lists_session(job.agent.as_str(), &native_session_id) {
        return excluded(
            "recorded-by-agent-harbor".to_string(),
            Some(native_session_id.clone()),
        )
        .await;
    }
    // The server holds the session as it is now (by the values it stored).
    let holds_as_is = prior.as_ref().is_some_and(|prior| {
        prior.converter_version == CONVERTER_VERSION
            && prior.native_len == converted.covered.len()
            && prior.native_sha256 == converted.covered.sha256_hex()
    });
    if let Some(prior) = prior.as_ref().filter(|prior| holds_as_is && settled(prior, quiet)) {
        if !context.dry_run && prior.fingerprint != fingerprint {
            let mut updated = prior.clone();
            updated.fingerprint = fingerprint.clone();
            updated.fingerprint_proves_unchanged = fingerprint_proves_unchanged;
            updated.updated_at = Utc::now();
            let _ = context.state.lock().await.put(key, updated);
        }
        let mut result = with_id(job.result(held_action(context, prior), None));
        result.session_id = Some(prior.session_id.clone());
        result.finalize_deferred = !prior.finalized;
        return result;
    }
    if context.dry_run {
        let detail = match &prior {
            None => "new",
            // Held as it is, its finalize no longer waits: the run would
            // finalize it.
            Some(prior) if holds_as_is && prior.deferred_at().is_some() => "finalize",
            Some(_) => "changed",
        };
        // The server holds every frame of a session whose finalize was
        // deferred: never `would-upload`, whatever the run would do next.
        let action = match &prior {
            Some(prior) if prior.deferred_at().is_some() => SessionAction::Growing,
            _ => SessionAction::WouldUpload,
        };
        let mut result = with_id(job.result(action, Some(detail.to_string())));
        result.finalize_deferred = action == SessionAction::Growing;
        return result;
    }
    // The finalize of a growth waits while the file is not quiet; a session
    // the state does not know, or whose first upload was never finalized,
    // is finalized at once (§3 "Finalize of a grown session").
    let finalized_before = prior.as_ref().is_some_and(FileState::finalized_before);
    let defer_growth_finalize = finalized_before && !quiet;

    let hooks = StateHooks {
        context,
        key: key.clone(),
        fingerprint: fingerprint.clone(),
        fingerprint_proves_unchanged,
        native_session_id: native_session_id.clone(),
        finalized_before,
    };
    let continued_in = continued_in(&converted);
    // A parent the recorder listed is never imported (it was excluded
    // above when it was this job), so the server cannot resolve its native
    // id: name the session that recorded it (Fleet-Session-Archive.md §3,
    // "Sub-agents and forks").
    let recorded_parent = converted
        .provenance
        .parent_native_session_id
        .as_deref()
        .and_then(|parent| context.ledger.recording_session(job.agent.as_str(), parent))
        .map(str::to_string);
    let converted = &converted;
    let upload = |target: Arc<ImportTarget>| {
        let hooks = &hooks;
        let continued_in = continued_in.clone();
        let recorded_parent = recorded_parent.clone();
        let known = prior.as_ref().map(|prior| prior.native_len);
        async move {
            let options = UploadOptions {
                device_id: context.device_id.clone(),
                known_native_len: known,
                continued_in_native_session_id: continued_in,
                parent_session_id: recorded_parent,
                defer_growth_finalize,
                limiter: context.limiter.as_ref(),
                hooks,
            };
            upload_converted_session(&target.client, converted, &options).await
        }
    };
    let Some(target) = context.target.lock().await.clone() else {
        return with_id(job.result(SessionAction::Failed, Some("no server".to_string())));
    };
    let mut outcome = upload(Arc::clone(&target)).await;
    if outcome
        .as_ref()
        .err()
        .and_then(UploadError::status)
        .is_some_and(|status| status == reqwest::StatusCode::FORBIDDEN)
        && target.credential == CredentialKind::Configured
    {
        if let Some(fallback) = fallback_target(context, &target).await {
            outcome = upload(fallback).await;
        }
    }
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            return with_id(job.result(SessionAction::Failed, Some(error.to_string())));
        }
    };
    let finished = FileState {
        session_id: outcome.session_id.clone(),
        native_session_id: native_session_id.clone(),
        converter_version: outcome.response.converter_version,
        native_len: outcome.response.native_len,
        native_sha256: outcome.response.native_sha256.clone(),
        finalized: outcome.finalized,
        // Recorded only after every frame was acknowledged, so a deferral in
        // the state always means the server holds the whole growth.
        unfinalized: (!outcome.finalized).then_some(Unfinalized::Deferred {
            acknowledged_seq: outcome.acknowledged_seq,
        }),
        fingerprint,
        fingerprint_proves_unchanged,
        updated_at: Utc::now(),
    };
    if let Err(error) = context.state.lock().await.put(key, finished) {
        tracing::warn!("could not record the import state: {error:#}");
    }
    let action = match outcome.action {
        SessionImportAction::Created => SessionAction::Created,
        SessionImportAction::Append => SessionAction::Appended,
        SessionImportAction::Reimport => SessionAction::Reimported,
        SessionImportAction::Unchanged | SessionImportAction::Verify
            if outcome.frames_uploaded > 0 =>
        {
            SessionAction::Resumed
        }
        SessionImportAction::Unchanged | SessionImportAction::Verify => SessionAction::Unchanged,
    };
    let mut result = with_id(job.result(action, None));
    result.session_id = Some(outcome.session_id);
    result.frames_uploaded = outcome.frames_uploaded;
    result.bytes_uploaded = outcome.bytes_uploaded;
    result.acknowledged_before = outcome.acknowledged_before;
    result.stale_generation_retries = outcome.stale_generation_retries;
    result.finalize_deferred = !outcome.finalized;
    result
}

/// Whether the native file whose fingerprint is `fingerprint` has been left
/// unchanged for [`GROWTH_FINALIZE_QUIET_PERIOD`] at `now`, so the finalize
/// of its growth is due. A file whose time cannot be read counts as quiet:
/// finalizing is the choice that never leaves a recording open.
fn file_is_quiet(fingerprint: Option<&Fingerprint>, now: DateTime<Utc>) -> bool {
    let period = chrono::Duration::from_std(GROWTH_FINALIZE_QUIET_PERIOD).unwrap_or_default();
    fingerprint
        .and_then(Fingerprint::modified)
        .is_none_or(|modified| now - modified >= period)
}

/// What a run reports for a session the server holds as it is: `unchanged`,
/// or `growing` in a dry run when its finalize was deferred
/// ([`SessionAction::Growing`]).
fn held_action(context: &RunContext, prior: &FileState) -> SessionAction {
    if context.dry_run && prior.deferred_at().is_some() {
        SessionAction::Growing
    } else {
        SessionAction::Unchanged
    }
}

/// Whether the server's copy of the session `prior` describes needs nothing
/// more from this run, once the session is as `prior` says: it is finalized,
/// or its finalize was deferred and the file is not yet `quiet`.
fn settled(prior: &FileState, quiet: bool) -> bool {
    prior.finalized || (prior.deferred_at().is_some() && !quiet)
}

/// After `refused` (the configured credential) was refused with `403`: the
/// target through an enrollment of this host, made once per run and shared.
async fn fallback_target(
    context: &RunContext,
    refused: &Arc<ImportTarget>,
) -> Option<Arc<ImportTarget>> {
    let mut current = context.target.lock().await;
    let target = current.as_ref()?;
    if !Arc::ptr_eq(target, refused) {
        // Another session already switched.
        return Some(Arc::clone(target));
    }
    match refused.enrollment_fallback(&context.daemon).await {
        Ok(Some(fallback)) => {
            let fallback = Arc::new(fallback);
            *current = Some(Arc::clone(&fallback));
            Some(fallback)
        }
        Ok(None) => None,
        Err(error) => {
            tracing::warn!("the enrollment's import token is unavailable: {error:#}");
            None
        }
    }
}

/// Keeps the per-file state as an upload goes, and applies the fault
/// injection of the tests.
struct StateHooks<'a> {
    context: &'a RunContext,
    key: StateKey,
    fingerprint: Option<Fingerprint>,
    fingerprint_proves_unchanged: bool,
    native_session_id: String,
    /// The state says an earlier upload of the session was finalized (or
    /// its finalize deferred): an `append` or `unchanged` registration then
    /// continues a growth ([`Unfinalized::Growing`]), not a first upload.
    finalized_before: bool,
}

#[async_trait::async_trait]
impl UploadHooks for StateHooks<'_> {
    /// The server stored the values of this registration before the upload:
    /// record them at once, so that a run killed during the upload sends the
    /// right `native_prefix` next time and resumes instead of re-importing.
    ///
    /// The reason the recording is not finalized goes with them: a first
    /// upload (`created`, `reimport`, or the rest of one) has none, so the
    /// next run finalizes it at once; a growth is [`Unfinalized::Growing`].
    async fn registered(&self, response: &SessionImportResponse) -> Result<()> {
        let unfinalized = match response.action {
            SessionImportAction::Append | SessionImportAction::Unchanged
                if self.finalized_before =>
            {
                Some(Unfinalized::Growing)
            }
            _ => None,
        };
        let pending = FileState {
            session_id: response.session_id.clone(),
            native_session_id: self.native_session_id.clone(),
            converter_version: response.converter_version,
            native_len: response.native_len,
            native_sha256: response.native_sha256.clone(),
            finalized: false,
            unfinalized,
            fingerprint: self.fingerprint.clone(),
            fingerprint_proves_unchanged: self.fingerprint_proves_unchanged,
            updated_at: Utc::now(),
        };
        self.context.state.lock().await.put(self.key.clone(), pending)
    }

    async fn appended(&self, _session_id: &str, _acknowledged_seq: u64) {
        self.context.fault.after_append();
    }
}

/// [`FAULT_ENV`].
struct FaultInjection {
    abort_after_appends: Option<u64>,
    appends: AtomicU64,
    /// `stall-conversion:<text>`: the text a stalled session's path contains.
    stall_conversion: Option<String>,
}

impl FaultInjection {
    fn from_env() -> Self {
        let value = std::env::var(FAULT_ENV).ok();
        let abort_after_appends = value
            .as_deref()
            .and_then(|value| value.strip_prefix("abort-after-appends:")?.parse().ok());
        let stall_conversion = value
            .as_deref()
            .and_then(|value| value.strip_prefix("stall-conversion:"))
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        Self {
            abort_after_appends,
            appends: AtomicU64::new(0),
            stall_conversion,
        }
    }

    /// Whether the conversion of the session at `path` is to wait forever.
    fn stalls_conversion(&self, path: &Path) -> bool {
        self.stall_conversion
            .as_deref()
            .is_some_and(|text| path.to_string_lossy().contains(text))
    }

    fn after_append(&self) {
        let appends = self.appends.fetch_add(1, Ordering::SeqCst) + 1;
        if self.abort_after_appends.is_some_and(|limit| appends >= limit) {
            kill_self();
        }
    }
}

/// End this process at once, as the `SIGKILL` that [`FAULT_ENV`] simulates
/// would: no destructor, flush or exit handler runs.
///
/// On Unix it sends itself `SIGKILL` rather than calling
/// [`std::process::abort`]: `SIGABRT` dumps core, and with a piped
/// `core_pattern` (systemd-coredump) and a nonzero `core_pipe_limit` the
/// kernel keeps the dying process until the helper has finished, which for a
/// debug `ah` of some 650 MB took 63-85 s on this host and timed the
/// killed-run test out. `SIGKILL` dumps no core
/// (<https://man7.org/linux/man-pages/man7/signal.7.html>, "Standard
/// signals"). Elsewhere, and should `kill` fail, it aborts.
fn kill_self() -> ! {
    #[cfg(unix)]
    // SAFETY: kill(2) takes no pointers; on success `SIGKILL`, which cannot
    // be caught, ends the process before the call returns.
    unsafe {
        libc::kill(libc::getpid(), libc::SIGKILL);
    }
    std::process::abort()
}

/// What a converted session says about whether it is one of Agent Harbor's
/// own test sessions: the originator and first working directory of its
/// covered records (JSON Lines in every mode), else the working directory the
/// conversion or the store row found.
fn pollution_facts(converted: &ConvertedSession, job: &Job) -> PollutionFacts {
    let mut facts = PollutionFacts::default();
    observe_record_lines(&mut facts, converted.covered.as_bytes());
    if let Some(cwd) = &converted.provenance.cwd {
        facts.add_cwd(Path::new(cwd));
    }
    if let Some(cwd) = &job.store_cwd {
        facts.add_cwd(Path::new(cwd));
    }
    facts
}

/// The test-pollution facts of a session whose conversion failed, read from
/// its native records: the lines of a file read as JSONL, and the working
/// directory a store's session row gave discovery. A store or a file read
/// whole is not split into lines; only its row's directory counts. An
/// unreadable file has no facts (the session stays `unconvertible`).
async fn unconverted_pollution_facts(job: &Job) -> PollutionFacts {
    let mut facts = PollutionFacts::default();
    if !job.in_store() && crate::session_file_cmd::reads_jsonl(job.agent, &job.path) {
        if let Ok(bytes) = tokio::fs::read(&job.path).await {
            observe_record_lines(&mut facts, &bytes);
        }
    }
    if let Some(cwd) = &job.store_cwd {
        facts.add_cwd(Path::new(cwd));
    }
    facts
}

/// Observe each JSON record line of `bytes` for test pollution
/// ([`PollutionFacts::observe_record`]).
fn observe_record_lines(facts: &mut PollutionFacts, bytes: &[u8]) {
    for line in bytes.split(|byte| *byte == b'\n') {
        // Only the first working directory counts, and originators are rare:
        // parse a line only while it can still tell something.
        if facts.cwd.is_some() && !contains(line, b"originator") {
            continue;
        }
        if let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) {
            facts.observe_record(&record);
        }
    }
}

/// The session a Claude Code transcript was continued in (its last
/// `continued-in` record's `continuedInSessionId`), which the conversion
/// carries raw (`specs/Fleet-Session-Archive.md` §3 "Sub-agents and forks").
fn continued_in(converted: &ConvertedSession) -> Option<String> {
    if converted.provenance.agent != SessionFileAgent::ClaudeCode {
        return None;
    }
    converted
        .covered
        .as_bytes()
        .split(|byte| *byte == b'\n')
        .rev()
        .filter(|line| contains(line, b"continued-in"))
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
        .filter(|record| {
            record.get("type").and_then(serde_json::Value::as_str) == Some("continued-in")
        })
        .filter_map(|record| {
            record
                .get("continuedInSessionId")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
        })
        .next()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// The first line of an error's chain, for the report.
fn first_line(error: &anyhow::Error) -> String {
    format!("{error:#}").lines().next().unwrap_or_default().to_string()
}

/// The human report.
pub fn format_report(report: &UploadReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if report.upload_disabled {
        out.push_str(
            "Uploads are disabled on this host ([import] upload = false); nothing was uploaded.\n",
        );
        return out;
    }
    let server = report.server.as_deref().unwrap_or("(no server resolved)");
    if report.dry_run {
        let _ = writeln!(out, "Dry run against {server}: nothing was uploaded.");
    } else {
        let _ = writeln!(out, "Imported into {server}.");
    }
    match report.changed_since {
        Some(since) => {
            let _ = writeln!(out, "  sessions changed since {}", since.to_rfc3339());
        }
        None => out.push_str("  all sessions\n"),
    }
    for (action, count) in &report.actions {
        let name = serde_json::to_value(action)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        let _ = writeln!(out, "  {name}: {count}");
    }
    if report.frames_uploaded > 0 {
        let _ = writeln!(
            out,
            "  uploaded {} frames, {} bytes",
            report.frames_uploaded, report.bytes_uploaded
        );
    }
    if report.finalize_deferred > 0 {
        let _ = writeln!(
            out,
            "  finalize deferred (still growing): {}",
            report.finalize_deferred
        );
    }
    for (reason, count) in &report.excluded {
        let _ = writeln!(out, "  excluded ({reason}): {count}");
    }
    for (reason, count) in &report.left_out {
        let _ = writeln!(out, "  left out ({reason}): {count}");
    }
    for session in &report.sessions {
        if matches!(
            session.action,
            SessionAction::Failed | SessionAction::Unconvertible
        ) {
            let _ = writeln!(
                out,
                "{}: {} {}: {}",
                if session.action == SessionAction::Failed {
                    "failed"
                } else {
                    "not converted"
                },
                session.agent.as_str(),
                session.path.display(),
                session.detail.as_deref().unwrap_or_default()
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fleet-Session-Archive.md §3 "Finalize of a grown session": the file
    /// is quiet once its latest time is six hours old (a store's write-ahead
    /// log counts), and a session whose finalize was deferred needs nothing
    /// from a run until then; a first upload never finalized always does.
    #[test]
    #[serial_test::parallel(env)]
    fn a_deferred_finalize_is_due_once_the_file_is_quiet() {
        let now = Utc::now();
        let at = |ago: chrono::Duration| {
            let nanos = (now - ago).timestamp_nanos_opt().unwrap();
            (10u64, nanos)
        };
        let hours = chrono::Duration::hours;
        let minutes = chrono::Duration::minutes;
        let recent = Fingerprint(vec![at(minutes(10))]);
        let old = Fingerprint(vec![at(hours(6) + minutes(1))]);
        let old_with_recent_wal = Fingerprint(vec![at(hours(7)), at(minutes(5))]);
        assert!(!file_is_quiet(Some(&recent), now));
        assert!(file_is_quiet(Some(&old), now));
        assert!(!file_is_quiet(Some(&old_with_recent_wal), now));
        assert!(file_is_quiet(None, now), "an unreadable time finalizes");

        let state = |finalized, unfinalized| FileState {
            session_id: "s".to_string(),
            native_session_id: "n".to_string(),
            converter_version: CONVERTER_VERSION,
            native_len: 1,
            native_sha256: "0".repeat(64),
            finalized,
            unfinalized,
            fingerprint: Some(recent.clone()),
            fingerprint_proves_unchanged: true,
            updated_at: now,
        };
        let deferred = state(
            false,
            Some(Unfinalized::Deferred {
                acknowledged_seq: 7,
            }),
        );
        assert!(settled(&deferred, false), "deferred, not yet quiet");
        assert!(!settled(&deferred, true), "deferred and quiet: finalize");
        assert!(settled(&state(true, None), false));
        assert!(settled(&state(true, None), true));
        for unfinished in [state(false, None), state(false, Some(Unfinalized::Growing))] {
            assert!(!settled(&unfinished, false), "{unfinished:?}");
            assert!(!settled(&unfinished, true), "{unfinished:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn since_takes_a_time_or_a_date() {
        assert_eq!(
            parse_since("2026-10-01").unwrap().to_rfc3339(),
            "2026-10-01T00:00:00+00:00"
        );
        assert_eq!(
            parse_since("2026-10-01T12:30:00+02:00").unwrap().to_rfc3339(),
            "2026-10-01T10:30:00+00:00"
        );
        assert!(parse_since("yesterday").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn excludes_match_prefixes_and_globs() {
        let excludes = ExcludePatterns::new(
            &[
                "/srv/scratch".to_string(),
                "/home/u/.claude/projects/*-private-*/**".to_string(),
            ],
            None,
        )
        .unwrap();
        assert!(excludes.matches(Path::new("/srv/scratch/a/b.jsonl")));
        assert!(!excludes.matches(Path::new("/srv/scratchpad/b.jsonl")));
        assert!(excludes.matches(Path::new("/home/u/.claude/projects/-x-private-y/s.jsonl")));
        assert!(!excludes.matches(Path::new("/home/u/.claude/projects/-x-y/s.jsonl")));
        assert!(ExcludePatterns::new(&["/a/[".to_string()], None).is_err());
    }

    /// A `~` in `[import] exclude` is the home discovery reads the stores
    /// under, so an exclude written against `~/.claude/projects/...` names the
    /// files discovery finds there: also under a home whose name holds glob
    /// characters (a `[`, and on Windows the `?` of a canonical, verbatim
    /// `\\?\` path), which neither makes a path entry a pattern nor
    /// breaks a pattern entry.
    #[test]
    #[serial_test::parallel(env)]
    fn a_tilde_exclude_expands_to_the_discovery_home() {
        let root = tempfile::tempdir().expect("root");
        let home = std::fs::canonicalize(root.path()).expect("canonical root").join("dev[1]");
        let excludes = ExcludePatterns::new(
            &[
                "~/.claude/projects/-x-private".to_string(),
                "~/.codex/sessions/**/rollout-*-secret.jsonl".to_string(),
            ],
            Some(&home),
        )
        .unwrap();
        let projects = home.join(".claude").join("projects");
        assert!(excludes.matches(&projects.join("-x-private").join("s.jsonl")));
        assert!(!excludes.matches(&projects.join("-x-public").join("s.jsonl")));
        let sessions = home.join(".codex").join("sessions");
        let rollout = sessions.join("2026").join("10").join("rollout-1-secret.jsonl");
        assert!(excludes.matches(&rollout));
        assert!(!excludes.matches(&sessions.join("2026").join("rollout-1.jsonl")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ledger_agent_names_are_the_imports() {
        for agent in SessionFileAgent::value_variants() {
            assert_eq!(
                recorded_native_sessions::ledger_agent_name(&agent.to_agent_type()),
                Some(agent.as_str()),
                "{agent:?}"
            );
        }
    }
}

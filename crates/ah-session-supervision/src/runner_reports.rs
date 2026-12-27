// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runner's side of its reports to the daemon: what a heartbeat and an
//! end record carry, and the optional disk spool (Agent Session Supervision
//! §3.3, operator decision 2026-11-25; milestone M4, deliverable 6).
//!
//! - [`RunnerReporter`] makes the reports of one runner: a heartbeat every
//!   `supervision.heartbeat-interval` (default `RUNNER_HEARTBEAT_INTERVAL`)
//!   with the runner's execution epoch and the state of its session cgroup
//!   (whether it holds a process, and the `memory.events` OOM counters), and
//!   one `ended` report with the end record of its execution. The epoch is
//!   the one the daemon's launch gave the runner (`--execution-epoch`,
//!   [`crate::runner_settings`]); a runner launched without one reports none,
//!   and the daemon stores none of its reports.
//! - [`RunnerReportSpool`] keeps the reports on disk while no daemon takes
//!   them. It is off by default (`supervision.report-spool`), capped
//!   (`supervision.report-spool-max-bytes`, default
//!   [`crate::runner_settings::DEFAULT_REPORT_SPOOL_MAX_BYTES`]), and lives in
//!   `supervision.report-spool-dir` or else beside the runner manifest, as
//!   `{session_id}.reports.jsonl`, owner-only, one report per line. It is
//!   emptied once a report has been written to a connection (the latest
//!   report supersedes the earlier ones), and removed when the runner exits
//!   after delivering its last report. The runner reads these settings from
//!   its flags only ([`crate::runner_settings`]), never from the environment.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_domain_types::session_supervision::{
    RUNNER_REPORT_SCHEMA, RunnerContainmentState, RunnerReport, RunnerReportKind,
};

use crate::runner_settings::RunnerSupervisionSettings;

/// The reports of one runner; see the [module docs](self).
#[derive(Debug, Clone)]
pub struct RunnerReporter {
    session_id: String,
    execution_epoch: Option<u64>,
    cgroup: Option<PathBuf>,
    unavailable: Option<String>,
    host_boot_id: String,
    runner_pid: u32,
    heartbeat_interval: Duration,
}

impl RunnerReporter {
    /// The reporter of this process, the runner of `session_id` launched
    /// under `execution_epoch`, whose session cgroup is `cgroup` (or which has
    /// none, for the reason `unavailable`).
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        execution_epoch: Option<u64>,
        cgroup: Option<PathBuf>,
        unavailable: Option<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            execution_epoch,
            cgroup,
            unavailable,
            host_boot_id: host_boot_id(),
            runner_pid: std::process::id(),
            heartbeat_interval: ah_domain_types::session_supervision::RUNNER_HEARTBEAT_INTERVAL,
        }
    }

    /// The same reporter, sending a heartbeat every `interval`
    /// (`supervision.heartbeat-interval`).
    #[must_use]
    pub fn with_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.heartbeat_interval = interval;
        self
    }

    /// How often this runner sends a heartbeat.
    #[must_use]
    pub fn heartbeat_interval(&self) -> Duration {
        self.heartbeat_interval
    }

    /// The session this runner records.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The containment state as read now.
    #[must_use]
    pub fn containment_state(&self) -> RunnerContainmentState {
        match &self.cgroup {
            Some(cgroup) => read_containment_state(cgroup),
            None => RunnerContainmentState {
                unavailable: Some(
                    self.unavailable
                        .clone()
                        .unwrap_or_else(|| "this runner has no session cgroup".to_string()),
                ),
                ..RunnerContainmentState::default()
            },
        }
    }

    /// A heartbeat, made now.
    #[must_use]
    pub fn heartbeat(&self) -> RunnerReport {
        self.report(RunnerReportKind::Heartbeat, None)
    }

    /// The `ended` report carrying `end`, the execution's end record.
    #[must_use]
    pub fn ended(&self, end: serde_json::Value) -> RunnerReport {
        self.report(RunnerReportKind::Ended, Some(end))
    }

    fn report(&self, kind: RunnerReportKind, end: Option<serde_json::Value>) -> RunnerReport {
        RunnerReport {
            schema: RUNNER_REPORT_SCHEMA,
            kind,
            session_id: self.session_id.clone(),
            execution_epoch: self.execution_epoch,
            runner_pid: self.runner_pid,
            host_boot_id: self.host_boot_id.clone(),
            sent_at_ms: now_ms(),
            containment: self.containment_state(),
            end,
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    })
}

/// This host's boot id, or `unknown` where it cannot be read (a report needs
/// one; `unknown` matches no recorded boot).
fn host_boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|text| text.trim().to_string())
        .ok()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// The state of the session cgroup `cgroup`: `populated` from
/// `cgroup.events`, the OOM counters from `memory.events`; a file that cannot
/// be read is named in `unavailable` and its fields are left out.
#[must_use]
pub fn read_containment_state(cgroup: &Path) -> RunnerContainmentState {
    let mut state = RunnerContainmentState {
        cgroup: Some(cgroup.display().to_string()),
        ..RunnerContainmentState::default()
    };
    let mut problems = Vec::new();
    match fs::read_to_string(cgroup.join("cgroup.events")) {
        Ok(text) => state.populated = field(&text, "populated").map(|value| value != 0),
        Err(error) => problems.push(format!("cgroup.events: {error}")),
    }
    match fs::read_to_string(cgroup.join("memory.events")) {
        Ok(text) => {
            state.oom_kill = field(&text, "oom_kill");
            state.oom_group_kill = field(&text, "oom_group_kill");
        }
        Err(error) => problems.push(format!("memory.events: {error}")),
    }
    if !problems.is_empty() {
        state.unavailable = Some(problems.join("; "));
    }
    state
}

/// The value of the `name value` line of a cgroup flat-keyed file.
fn field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key == name).then(|| value.trim().parse().ok()).flatten()
    })
}

/// The runner's report spool; see the [module docs](self).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerReportSpool {
    path: PathBuf,
    max_bytes: u64,
}

impl RunnerReportSpool {
    /// The spool file of `session_id` in `dir` (the runner manifest's
    /// directory). The id is encoded as the runner manifest's file name
    /// encodes it (`ah_core::task_manager_wire::runner_manifest_file_name`):
    /// ASCII letters, digits, `_` and `-` as they are, every other byte as
    /// `%XX`. So the file stays in `dir` whatever the id holds (`/`, `..`),
    /// and the spool of one session never names another's.
    #[must_use]
    pub fn path_for(dir: &Path, session_id: &str) -> PathBuf {
        let mut name = String::with_capacity(session_id.len() + 14);
        for byte in session_id.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                name.push(char::from(byte));
            } else {
                name.push_str(&format!("%{byte:02X}"));
            }
        }
        name.push_str(".reports.jsonl");
        dir.join(name)
    }

    /// A spool at `path` capped at `max_bytes` (at least one report's worth
    /// is always kept, however small the cap).
    #[must_use]
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self { path, max_bytes }
    }

    /// The spool of `session_id` as `settings` configure it: `None` when
    /// `supervision.report-spool` is off, else in
    /// `supervision.report-spool-dir`, or beside the runner manifest
    /// `manifest` when no directory is configured (`None` when there is no
    /// manifest either).
    #[must_use]
    pub fn configured(
        settings: &RunnerSupervisionSettings,
        manifest: Option<&Path>,
        session_id: &str,
    ) -> Option<Self> {
        let dir = settings.spool_dir(manifest)?;
        Some(Self::new(
            Self::path_for(&dir, session_id),
            settings.report_spool_max_bytes,
        ))
    }

    /// The spool file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The reports in the spool, oldest first; lines that do not read as a
    /// report are skipped. An absent spool is empty.
    ///
    /// # Errors
    ///
    /// The read error of a spool that exists.
    pub fn reports(&self) -> io::Result<Vec<RunnerReport>> {
        match fs::read_to_string(&self.path) {
            Ok(text) => Ok(text
                .lines()
                .filter_map(|line| RunnerReport::from_json(line.as_bytes()).ok())
                .collect()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    /// The report to send first: the latest, except that an `ended` report
    /// is not displaced by a later heartbeat of its epoch.
    ///
    /// # Errors
    ///
    /// As [`Self::reports`].
    pub fn latest(&self) -> io::Result<Option<RunnerReport>> {
        let mut latest: Option<RunnerReport> = None;
        for report in self.reports()? {
            if latest.as_ref().is_none_or(|kept| report.may_replace(kept)) {
                latest = Some(report);
            }
        }
        Ok(latest)
    }

    /// Append `report`. When the spool would pass its cap, it keeps the
    /// newest reports that fit, `ended` ones before heartbeats, and always
    /// at least `report` itself.
    ///
    /// # Errors
    ///
    /// An invalid report, or the spool's read or write error.
    pub fn append(&self, report: &RunnerReport) -> io::Result<()> {
        let line = report
            .to_json()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        let mut lines: Vec<(RunnerReportKind, String)> = self
            .reports()?
            .into_iter()
            .filter_map(|kept| kept.to_json().ok().map(|text| (kept.kind, text)))
            .collect();
        lines.push((report.kind, line));
        let size = |lines: &[(RunnerReportKind, String)]| -> u64 {
            lines.iter().map(|(_, text)| text.len() as u64 + 1).sum()
        };
        while lines.len() > 1 && size(&lines) > self.max_bytes {
            // The oldest heartbeat goes first; then the oldest report of any
            // kind. The newest report (the one appended) always stays.
            let last = lines.len() - 1;
            let victim = lines[..last]
                .iter()
                .position(|(kind, _)| *kind == RunnerReportKind::Heartbeat)
                .unwrap_or(0);
            lines.remove(victim);
        }
        let mut text = String::new();
        for (_, line) in &lines {
            text.push_str(line);
            text.push('\n');
        }
        write_owner_only(&self.path, text.as_bytes())
    }

    /// Remove the spool: its reports were delivered. An absent spool is
    /// already clear. A temporary file an interrupted append left goes too.
    ///
    /// # Errors
    ///
    /// The removal error.
    pub fn clear(&self) -> io::Result<()> {
        remove_if_present(&temporary_sibling(&self.path))?;
        remove_if_present(&self.path)
    }
}

/// What rehydration knows of the obligation of a spool's session: whether it
/// is terminal, and the report the daemon stored for it last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpoolObligation {
    /// The obligation is terminal.
    pub terminal: bool,
    /// The latest report the daemon stored (`latest_heartbeat_json`).
    pub stored: Option<RunnerReport>,
}

/// Why rehydration removed a spool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpoolRemovalReason {
    /// The spool held no report.
    Empty,
    /// Its latest report had reached the daemon: the stored report is that
    /// report, or the end record of the same epoch.
    Delivered,
    /// Its reports never reached a daemon, and the file is older than
    /// `supervision.report-spool-retention`.
    RetentionExpired {
        /// The file's age, in seconds.
        age_secs: u64,
    },
}

/// What rehydration did with one spool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpoolCleanupOutcome {
    /// Removed, for this reason.
    Removed(SpoolRemovalReason),
    /// Left in place, for this reason.
    Kept(String),
    /// Removal was due and failed.
    Failed(String),
}

/// The record of one spool rehydration considered (manager decision
/// 2026-11-26, not yet seen by the operator), as the cgroup removals of an
/// ended execution are recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpoolCleanupRecord {
    /// The spool file.
    pub path: PathBuf,
    /// The session its name encodes, when it decodes.
    pub session_id: Option<String>,
    /// What was done.
    pub outcome: SpoolCleanupOutcome,
}

impl RunnerReportSpool {
    /// Rehydration's decision on this spool (Agent Session Supervision §3.3,
    /// "Spool"; manager decision 2026-11-26, not yet seen by the operator):
    /// only a spool of a **terminal** obligation goes; it goes at once when it
    /// is empty or its latest report was delivered, and an undelivered one
    /// only once the file is older than `retention`. `now` is the time it is
    /// judged at.
    pub fn settle_for_terminal(
        &self,
        obligation: &SpoolObligation,
        retention: Duration,
        now: SystemTime,
    ) -> SpoolCleanupOutcome {
        if !obligation.terminal {
            return SpoolCleanupOutcome::Kept("the obligation is open".to_string());
        }
        let reason = match self.latest() {
            Err(error) => return SpoolCleanupOutcome::Kept(format!("unreadable: {error}")),
            Ok(None) => SpoolRemovalReason::Empty,
            Ok(Some(latest)) if delivered(&latest, obligation.stored.as_ref()) => {
                SpoolRemovalReason::Delivered
            }
            Ok(Some(_)) => {
                let modified = match fs::metadata(&self.path).and_then(|meta| meta.modified()) {
                    Ok(modified) => modified,
                    Err(error) => {
                        return SpoolCleanupOutcome::Kept(format!(
                            "its age is unreadable: {error}"
                        ));
                    }
                };
                let age = now.duration_since(modified).unwrap_or_default();
                if age <= retention {
                    return SpoolCleanupOutcome::Kept(format!(
                        "undelivered and {} s old, inside the {} s retention",
                        age.as_secs(),
                        retention.as_secs()
                    ));
                }
                SpoolRemovalReason::RetentionExpired {
                    age_secs: age.as_secs(),
                }
            }
        };
        match self.clear() {
            Ok(()) => SpoolCleanupOutcome::Removed(reason),
            Err(error) => SpoolCleanupOutcome::Failed(error.to_string()),
        }
    }
}

/// Whether the spooled `latest` report reached the daemon, whose latest stored
/// report is `stored`.
fn delivered(latest: &RunnerReport, stored: Option<&RunnerReport>) -> bool {
    stored.is_some_and(|stored| {
        stored == latest
            || (stored.kind == RunnerReportKind::Ended
                && stored.execution_epoch == latest.execution_epoch)
    })
}

/// The session id a spool file name encodes ([`RunnerReportSpool::path_for`]),
/// or `None` for a name that is not one.
#[must_use]
pub fn spool_session_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let encoded = name.strip_suffix(".reports.jsonl")?;
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut chars = encoded.bytes();
    while let Some(byte) = chars.next() {
        if byte == b'%' {
            let high = char::from(chars.next()?).to_digit(16)?;
            let low = char::from(chars.next()?).to_digit(16)?;
            bytes.push(u8::try_from(high * 16 + low).ok()?);
        } else if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
            bytes.push(byte);
        } else {
            return None;
        }
    }
    String::from_utf8(bytes).ok()
}

/// Rehydration's pass over the spool directory `dir`: each spool whose
/// session `lookup` knows is settled ([`RunnerReportSpool::settle_for_terminal`])
/// and the outcome recorded and logged; a spool of a session with no
/// obligation is left. Returns a record per spool file.
pub fn clean_spool_directory(
    dir: &Path,
    lookup: impl Fn(&str) -> Option<SpoolObligation>,
    retention: Duration,
    now: SystemTime,
) -> Vec<SpoolCleanupRecord> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.to_string_lossy().ends_with(".reports.jsonl") {
            continue;
        }
        let session_id = spool_session_id(&path);
        let outcome = match session_id.as_deref().map(|id| (id, lookup(id))) {
            None => SpoolCleanupOutcome::Kept("its name encodes no session".to_string()),
            Some((_, None)) => {
                SpoolCleanupOutcome::Kept("no obligation names its session".to_string())
            }
            Some((_, Some(obligation))) => RunnerReportSpool::new(path.clone(), u64::MAX)
                .settle_for_terminal(&obligation, retention, now),
        };
        match &outcome {
            SpoolCleanupOutcome::Removed(reason) => tracing::info!(
                path = %path.display(), session_id = ?session_id, ?reason,
                "removed the report spool of a terminal session"
            ),
            SpoolCleanupOutcome::Failed(error) => tracing::warn!(
                path = %path.display(), session_id = ?session_id, %error,
                "could not remove the report spool of a terminal session"
            ),
            SpoolCleanupOutcome::Kept(_) => {}
        }
        records.push(SpoolCleanupRecord {
            path,
            session_id,
            outcome,
        });
    }
    records.sort_by(|a, b| a.path.cmp(&b.path));
    records
}

/// Remove `path`; an absent file is not an error.
fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The temporary file an append writes before renaming it into place.
fn temporary_sibling(path: &Path) -> PathBuf {
    path.with_extension("jsonl.tmp")
}

/// Write `bytes` to `path` through a temporary sibling renamed into place,
/// created owner-only, so a reader never sees half a spool. A write that
/// fails removes its temporary file.
fn write_owner_only(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = temporary_sibling(path);
    let written = (|| {
        // A temporary file left by an earlier, interrupted write is replaced,
        // not reused: a new file is created with the owner-only mode.
        remove_if_present(&tmp)?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reporter() -> RunnerReporter {
        RunnerReporter::new("s-1", Some(4), None, Some("no cgroup here".into()))
    }

    #[test]
    fn the_heartbeat_interval_is_the_configured_one() {
        assert_eq!(
            reporter().heartbeat_interval(),
            ah_domain_types::session_supervision::RUNNER_HEARTBEAT_INTERVAL
        );
        let reporter = reporter().with_heartbeat_interval(Duration::from_secs(2));
        assert_eq!(reporter.heartbeat_interval(), Duration::from_secs(2));
    }

    #[test]
    fn reports_carry_the_epoch_and_the_reason_for_no_cgroup() {
        let report = reporter().heartbeat();
        assert_eq!(report.kind, RunnerReportKind::Heartbeat);
        assert_eq!(report.execution_epoch, Some(4));
        assert_eq!(report.runner_pid, std::process::id());
        assert_eq!(
            report.containment.unavailable.as_deref(),
            Some("no cgroup here")
        );
        report.validate().expect("a valid heartbeat");
        let ended = reporter().ended(serde_json::json!({"x": 1}));
        assert_eq!(ended.kind, RunnerReportKind::Ended);
        ended.validate().expect("a valid end report");
    }

    #[test]
    fn the_containment_state_is_read_from_the_cgroup_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
        fs::write(
            dir.path().join("memory.events"),
            "low 0\nhigh 0\nmax 2\noom 1\noom_kill 1\noom_group_kill 0\n",
        )
        .unwrap();
        let state = read_containment_state(dir.path());
        assert_eq!(state.populated, Some(true));
        assert_eq!(state.oom_kill, Some(1));
        assert_eq!(state.oom_group_kill, Some(0));
        assert_eq!(state.unavailable, None);
        fs::remove_file(dir.path().join("memory.events")).unwrap();
        let state = read_containment_state(dir.path());
        assert_eq!(state.oom_kill, None);
        assert!(state.unavailable.is_some_and(|why| why.contains("memory.events")));
    }

    /// `supervision.report-spool` off (the default), there is no spool; on,
    /// it lives beside the manifest, or in `supervision.report-spool-dir`.
    #[test]
    fn the_spool_is_off_unless_enabled_and_lives_beside_the_manifest() {
        let manifest = Path::new("/run/user/1/ah/runners/s-1.json");
        let off = RunnerSupervisionSettings::default();
        assert_eq!(
            RunnerReportSpool::configured(&off, Some(manifest), "s-1"),
            None
        );
        let on = RunnerSupervisionSettings {
            report_spool: true,
            ..RunnerSupervisionSettings::default()
        };
        let spool = RunnerReportSpool::configured(&on, Some(manifest), "s-1").expect("enabled");
        assert_eq!(
            spool.path(),
            Path::new("/run/user/1/ah/runners/s-1.reports.jsonl")
        );
        assert_eq!(
            spool.max_bytes,
            crate::runner_settings::DEFAULT_REPORT_SPOOL_MAX_BYTES
        );
        // No manifest and no directory: nowhere to spool.
        assert_eq!(RunnerReportSpool::configured(&on, None, "s-1"), None);
        let elsewhere = RunnerSupervisionSettings {
            report_spool_dir: Some(PathBuf::from("/var/tmp/ah-spool")),
            report_spool_max_bytes: 8192,
            ..on
        };
        let spool = RunnerReportSpool::configured(&elsewhere, None, "s-1").expect("enabled");
        assert_eq!(
            spool.path(),
            Path::new("/var/tmp/ah-spool/s-1.reports.jsonl")
        );
        assert_eq!(spool.max_bytes, 8192);
    }

    /// The session id is encoded into the file name, so the spool never
    /// leaves the manifest's directory.
    #[test]
    fn the_spool_path_stays_in_the_manifest_directory() {
        let dir = Path::new("/run/user/1/ah/runners");
        assert_eq!(
            RunnerReportSpool::path_for(dir, "ses_1-a"),
            dir.join("ses_1-a.reports.jsonl")
        );
        let hostile = RunnerReportSpool::path_for(dir, "../../etc/x");
        assert_eq!(hostile.parent(), Some(dir));
        assert_eq!(
            hostile.file_name().and_then(|name| name.to_str()),
            Some("%2E%2E%2F%2E%2E%2Fetc%2Fx.reports.jsonl")
        );
    }

    /// The cap keeps the newest reports, an end record before heartbeats,
    /// and the latest report is the end record, not a later heartbeat of
    /// its epoch.
    #[test]
    fn the_spool_is_capped_keeps_the_end_record_and_is_cleared() {
        let dir = tempfile::tempdir().expect("tempdir");
        let one = reporter().heartbeat().to_json().unwrap().len() as u64 + 1;
        let spool = RunnerReportSpool::new(dir.path().join("s-1.reports.jsonl"), 3 * one + 400);
        let end = reporter().ended(serde_json::json!({"class": "vanished"}));
        spool.append(&reporter().heartbeat()).unwrap();
        spool.append(&end).unwrap();
        for _ in 0..5 {
            spool.append(&reporter().heartbeat()).unwrap();
        }
        let kept = spool.reports().unwrap();
        let size: u64 = fs::metadata(spool.path()).unwrap().len();
        assert!(size <= 3 * one + 400, "{size} bytes kept");
        assert!(kept.contains(&end), "the end record was dropped: {kept:?}");
        assert_eq!(spool.latest().unwrap(), Some(end));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(spool.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // An interrupted append's temporary file goes with the spool.
        let tmp = temporary_sibling(spool.path());
        fs::write(&tmp, b"half").unwrap();
        spool.clear().unwrap();
        assert!(!spool.path().exists());
        assert!(!tmp.exists(), "the temporary file was left behind");
        spool.clear().expect("clearing an absent spool");
        assert_eq!(spool.latest().unwrap(), None);
    }

    /// Manager decision 2026-11-26: a terminal session's spool goes when it is
    /// empty or delivered; an undelivered one only past the retention; an open
    /// session's spool stays; each outcome is recorded.
    #[test]
    fn test_session_supervision_spool_cleanup_follows_the_obligation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spool =
            |id: &str| RunnerReportSpool::new(RunnerReportSpool::path_for(dir.path(), id), 1 << 20);
        let end = reporter().ended(serde_json::json!({"class": "vanished"}));
        let beat = reporter().heartbeat();
        for (id, report) in [
            ("open", &beat),
            ("delivered", &end),
            ("undelivered", &beat),
            ("unknown", &beat),
        ] {
            spool(id).append(report).unwrap();
        }
        fs::write(RunnerReportSpool::path_for(dir.path(), "empty"), b"").unwrap();
        let lookup = |id: &str| match id {
            "open" => Some(SpoolObligation {
                terminal: false,
                stored: None,
            }),
            "delivered" => Some(SpoolObligation {
                terminal: true,
                stored: Some(end.clone()),
            }),
            "undelivered" | "empty" => Some(SpoolObligation {
                terminal: true,
                stored: None,
            }),
            _ => None,
        };
        let retention = Duration::from_secs(3600);
        let records = clean_spool_directory(dir.path(), lookup, retention, SystemTime::now());
        let outcome = |id: &str| {
            records
                .iter()
                .find(|record| record.session_id.as_deref() == Some(id))
                .map(|record| record.outcome.clone())
                .expect(id)
        };
        assert_eq!(records.len(), 5);
        assert!(matches!(outcome("open"), SpoolCleanupOutcome::Kept(_)));
        assert!(matches!(outcome("unknown"), SpoolCleanupOutcome::Kept(_)));
        assert!(matches!(
            outcome("undelivered"),
            SpoolCleanupOutcome::Kept(_)
        ));
        assert_eq!(
            outcome("delivered"),
            SpoolCleanupOutcome::Removed(SpoolRemovalReason::Delivered)
        );
        assert_eq!(
            outcome("empty"),
            SpoolCleanupOutcome::Removed(SpoolRemovalReason::Empty)
        );
        assert!(spool("open").path().exists());
        assert!(spool("undelivered").path().exists());
        assert!(!spool("delivered").path().exists());
        // Past the retention, the undelivered spool goes too.
        let later = SystemTime::now() + Duration::from_secs(7200);
        let records = clean_spool_directory(dir.path(), lookup, retention, later);
        assert!(
            records.iter().any(|record| record.session_id.as_deref() == Some("undelivered")
                && matches!(
                    record.outcome,
                    SpoolCleanupOutcome::Removed(SpoolRemovalReason::RetentionExpired { .. })
                ))
        );
        assert!(!spool("undelivered").path().exists());
        assert!(spool("open").path().exists());
    }

    #[test]
    fn a_spool_name_decodes_to_its_session() {
        let dir = Path::new("/run/ah");
        for id in ["ses_1-a", "../../etc/x", "a b"] {
            assert_eq!(
                spool_session_id(&RunnerReportSpool::path_for(dir, id)).as_deref(),
                Some(id)
            );
        }
        assert_eq!(spool_session_id(Path::new("/run/ah/x.json")), None);
        assert_eq!(
            spool_session_id(Path::new("/run/ah/a.b.reports.jsonl")),
            None
        );
    }
}

/// What [`store_carried_report`] did with a runner report a daemon received
/// in its carrier on an attested recorder control connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CarriedReport {
    /// It reached the obligation store, which decided as it says.
    Recorded(ah_local_db::RunnerReportRecording),
    /// It is not a runner report.
    Malformed(String),
    /// It names another session than the connection's.
    OtherSession(String),
    /// The session has no row, so no tenant to store it under.
    NoSessionRow,
    /// A heartbeat the stored one equals but for its time: held in memory,
    /// written on a change, at the coarse mark, for an end record and at
    /// shutdown (§3.3 rule 3, `runner_beats`).
    Held,
}

/// How many times [`store_carried_report`] tries to store one report while
/// the ledger is busy (Agent Session Supervision §3.3, "Storing on a busy
/// ledger"): the first attempt and three retries.
pub const CARRIED_REPORT_STORE_ATTEMPTS: u32 = 4;

/// The pause before [`store_carried_report`]'s first retry on a busy ledger;
/// each later pause doubles it (100, 200 and 400 ms). Each attempt already
/// waits on the ledger's busy timeout, so the pauses only space them.
pub const CARRIED_REPORT_RETRY_FIRST_DELAY: Duration = Duration::from_millis(100);

/// Store a runner report carried on the attested recorder control
/// connection of `session_id` (Agent Session Supervision §3.3) as its
/// obligation's latest, under the session's tenant. The one storing path of
/// every socket a daemon takes a runner's control link on: its recording
/// aggregator's stable socket and its task executor's own; the caller checks
/// that the connection is the attested recorder's and, for a runner it did
/// not launch, that it adopted it (§4).
///
/// A busy ledger ([`ah_local_db::Error::is_busy`]) is tried again, up to
/// [`CARRIED_REPORT_STORE_ATTEMPTS`] attempts in all (§3.3, "Storing on a
/// busy ledger"): the runner sends a report once per registration of its
/// connection, so a report dropped here is not sent again, and a dropped
/// `ended` report leaves its lost session unrecovered (§4, "When the
/// supervisor runs"). A report still not stored after the last attempt is
/// logged as an error naming its session, epoch and kind, and its error
/// returned.
///
/// # Errors
///
/// A database error reading the session's tenant or storing the report.
pub async fn store_carried_report(
    pool: &ah_local_db::AnyPool,
    session_id: &str,
    report_json: &[u8],
) -> ah_local_db::Result<CarriedReport> {
    store_carried_report_aged(pool, session_id, report_json, std::time::Duration::ZERO).await
}

/// [`store_carried_report`] for a report that arrived `age` ago: stored with
/// the arrival time of `age` before now (the daemon's shutdown writes beats it
/// held in memory with the time it saw them). The busy-ledger retry applies
/// here too, and each attempt stores the age as of that attempt (`age` plus
/// the time spent on the earlier ones), so a retried report keeps the
/// arrival time it had, not the time the ledger freed up.
///
/// # Errors
///
/// As [`store_carried_report`].
pub async fn store_carried_report_aged(
    pool: &ah_local_db::AnyPool,
    session_id: &str,
    report_json: &[u8],
    age: std::time::Duration,
) -> ah_local_db::Result<CarriedReport> {
    let report = match RunnerReport::from_json(report_json) {
        Ok(report) => report,
        Err(error) => return Ok(CarriedReport::Malformed(error.to_string())),
    };
    if report.session_id != session_id {
        return Ok(CarriedReport::OtherSession(report.session_id));
    }
    // The first attempt stores `age` as given; a retry adds the time spent
    // since. Not added on the first attempt: the store rounds a fraction of
    // a second up to a whole one, so even its microseconds would date every
    // fresh report a second early.
    let started = std::time::Instant::now();
    let mut first_attempt = true;
    let (stored, attempts) = retry_while_busy(
        CARRIED_REPORT_STORE_ATTEMPTS,
        CARRIED_REPORT_RETRY_FIRST_DELAY,
        |attempt, error| {
            tracing::warn!(
                session = %session_id,
                epoch = ?report.execution_epoch,
                kind = ?report.kind,
                attempt,
                %error,
                "the ledger is busy; storing the runner report again"
            );
        },
        || {
            let age = if std::mem::take(&mut first_attempt) {
                age
            } else {
                age.saturating_add(started.elapsed())
            };
            store_report(pool, session_id, &report, age)
        },
    )
    .await;
    let recorded = match stored {
        Ok(Some(recorded)) => recorded,
        Ok(None) => return Ok(CarriedReport::NoSessionRow),
        Err(error) => {
            tracing::error!(
                session = %session_id,
                epoch = ?report.execution_epoch,
                kind = ?report.kind,
                attempts,
                busy = error.is_busy(),
                %error,
                "the runner report could not be stored"
            );
            return Err(error);
        }
    };
    Ok(CarriedReport::Recorded(recorded))
}

/// One attempt of [`store_carried_report_aged`]: the session's tenant, then
/// the report stored under it as one that arrived `age` ago; `None` when the
/// session has no row.
async fn store_report(
    pool: &ah_local_db::AnyPool,
    session_id: &str,
    report: &RunnerReport,
    age: Duration,
) -> ah_local_db::Result<Option<ah_local_db::RunnerReportRecording>> {
    let Some(org_id) = ah_local_db::SessionStore::tenant_id_for_session(pool, session_id).await?
    else {
        return Ok(None);
    };
    let tenant = ah_local_db::TenantContext::new(ah_local_db::TenantId::new(org_id)?);
    let store = ah_local_db::SessionObligationStore::new(pool, &tenant);
    store.record_runner_report_aged(report, age).await.map(Some)
}

/// Run `operation` until it succeeds, fails with an error that is not a busy
/// ledger ([`ah_local_db::Error::is_busy`]), or has run `attempts` times
/// (at least once), pausing `first_delay` before the first retry and twice
/// the previous pause before each later one. `on_retry` hears of each busy
/// failure that is tried again, with its attempt's number (from 1). Returns
/// the last outcome and how many attempts ran.
async fn retry_while_busy<T, Op, Fut>(
    attempts: u32,
    first_delay: Duration,
    mut on_retry: impl FnMut(u32, &ah_local_db::Error),
    mut operation: Op,
) -> (ah_local_db::Result<T>, u32)
where
    Op: FnMut() -> Fut,
    Fut: std::future::Future<Output = ah_local_db::Result<T>>,
{
    let mut delay = first_delay;
    let mut attempt = 1;
    loop {
        let outcome = operation().await;
        match outcome {
            Err(error) if error.is_busy() && attempt < attempts => {
                on_retry(attempt, &error);
                tokio::time::sleep(delay).await;
                delay = delay.saturating_mul(2);
                attempt += 1;
            }
            outcome => return (outcome, attempt),
        }
    }
}

#[cfg(test)]
mod busy_ledger_tests {
    //! [`retry_while_busy`], the bounded retry of [`store_carried_report`],
    //! against real SQLite busy errors: a writer holds a file-backed WAL
    //! ledger's write lock on one pooled connection while each attempt asks
    //! for it on the other, whose busy timeout is zero so that it fails at
    //! once instead of waiting. Nothing is mocked: the errors are the ones
    //! SQLite returns.

    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    use ah_local_db::{Database, PoolConfig};
    use sqlx::pool::PoolConnection;

    /// A file-backed ledger with two pooled connections: the returned one
    /// holds the write lock (`BEGIN IMMEDIATE`), and the pool's other one,
    /// which every attempt gets, does not wait on a busy ledger.
    async fn ledger_with_a_held_write_lock(
        dir: &std::path::Path,
    ) -> (Database, PoolConnection<sqlx::Any>) {
        let db = Database::open(
            &format!("sqlite:{}", dir.join("ledger.sqlite").display()),
            &PoolConfig {
                min_connections: 1,
                max_connections: 2,
                ..PoolConfig::default()
            },
        )
        .await
        .expect("open a file-backed SQLite ledger");
        let mut blocker = db.pool().acquire().await.expect("the blocking connection");
        let mut attempts = db.pool().acquire().await.expect("the attempts' connection");
        sqlx::query("PRAGMA busy_timeout = 0")
            .execute(&mut *attempts)
            .await
            .expect("attempts do not wait on a busy ledger");
        drop(attempts);
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("hold the write lock");
        (db, blocker)
    }

    /// One attempt: take the write lock and commit, as a report's store
    /// does first on SQLite.
    async fn write_attempt(db: &Database, count: &AtomicU32) -> ah_local_db::Result<()> {
        count.fetch_add(1, Ordering::SeqCst);
        let mut connection = db.pool().acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *connection).await?;
        sqlx::query("COMMIT").execute(&mut *connection).await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_busy_ledger_is_tried_again_until_the_write_succeeds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (db, mut blocker) = ledger_with_a_held_write_lock(dir.path()).await;
        let count = AtomicU32::new(0);
        let mut retried = Vec::new();
        let release = async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            sqlx::query("COMMIT")
                .execute(&mut *blocker)
                .await
                .expect("release the write lock");
        };
        let ((outcome, attempts), ()) = tokio::join!(
            retry_while_busy(
                CARRIED_REPORT_STORE_ATTEMPTS,
                CARRIED_REPORT_RETRY_FIRST_DELAY,
                |attempt, error| retried.push((attempt, error.is_busy())),
                || write_attempt(&db, &count),
            ),
            release
        );
        outcome.expect("the write succeeds once the lock is released");
        assert!(attempts > 1, "the lock was held at the first attempt");
        assert_eq!(attempts, count.load(Ordering::SeqCst));
        assert_eq!(
            retried,
            (1..attempts).map(|attempt| (attempt, true)).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn a_ledger_busy_past_the_bound_is_reported_busy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (db, _blocker) = ledger_with_a_held_write_lock(dir.path()).await;
        let count = AtomicU32::new(0);
        let (outcome, attempts) = retry_while_busy(
            CARRIED_REPORT_STORE_ATTEMPTS,
            Duration::from_millis(5),
            |_, _| {},
            || write_attempt(&db, &count),
        )
        .await;
        let error = outcome.expect_err("the lock is never released");
        assert!(error.is_busy(), "not a busy error: {error}");
        assert_eq!(attempts, CARRIED_REPORT_STORE_ATTEMPTS);
        assert_eq!(count.load(Ordering::SeqCst), CARRIED_REPORT_STORE_ATTEMPTS);
    }

    #[tokio::test]
    async fn an_error_that_is_not_a_busy_ledger_is_not_tried_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (db, _blocker) = ledger_with_a_held_write_lock(dir.path()).await;
        let count = AtomicU32::new(0);
        let (counter, ledger) = (&count, &db);
        let (outcome, attempts) = retry_while_busy(
            CARRIED_REPORT_STORE_ATTEMPTS,
            Duration::from_millis(5),
            |_, _| {},
            || async move {
                counter.fetch_add(1, Ordering::SeqCst);
                sqlx::query("SELECT * FROM no_such_table").execute(ledger.pool()).await?;
                Ok::<(), ah_local_db::Error>(())
            },
        )
        .await;
        let error = outcome.expect_err("there is no such table");
        assert!(
            !error.is_busy(),
            "a missing table is not a busy ledger: {error}"
        );
        assert_eq!((attempts, count.load(Ordering::SeqCst)), (1, 1));
    }
}

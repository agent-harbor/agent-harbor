// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration keys of a supervised session's runner, and how the daemon
//! hands their values to the runner it starts (Agent Session Supervision §3.3;
//! the operator's decision of 2026-11-26 that every knob of §3.3 is a
//! configuration key, `specs/Configuration.md` § "`[supervision]` Section").
//!
//! | Key                                  | Default            | Runner flag                  |
//! | ------------------------------------ | ------------------ | ---------------------------- |
//! | `supervision.report-spool`           | `false`            | `--report-spool`             |
//! | `supervision.report-spool-max-bytes` | `65536`            | `--report-spool-max-bytes`   |
//! | `supervision.report-spool-dir`       | the manifest's dir | `--report-spool-dir`         |
//! | `supervision.heartbeat-interval`     | `5s`               | `--heartbeat-interval`       |
//! | `supervision.stale-after`            | 3 × the interval   | none (the daemon's own)      |
//! | `supervision.report-spool-retention` | `7d`               | none (the daemon's own)      |
//!
//! Every key has scope `host` (`specs/Configuration.md` § "Key scopes",
//! CKS-AREQ2): the daemon reads it from the host's own layers (system, managed
//! and user files), never a workspace, repository or database layer, and admits
//! no process input (no `AH_*` variable, no daemon flag). The daemon resolves
//! the values once, when it starts, and passes them to each runner it starts
//! as the runner flags above, together with the execution epoch of that
//! launch (`--execution-epoch`, the daemon-to-runner hand-off of §3.3; not a
//! key). A runner reads only its flags, never the environment: a runner the
//! daemon did not start has no epoch, spools nothing and sends heartbeats at
//! the default interval that no daemon stores.
//!
//! A value that does not parse, or is out of its bounds, is reported as a
//! [`SettingWarning`] and the default stands, as the daemon treats its other
//! malformed host keys.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::session_supervision::{
    RUNNER_HEARTBEAT_INTERVAL, RUNNER_MISSED_HEARTBEATS_BEFORE_STALE,
};

/// `supervision.report-spool`: whether the runner spools its reports to disk.
pub const KEY_REPORT_SPOOL: &str = "supervision.report-spool";
/// `supervision.report-spool-max-bytes`: the spool's size cap.
pub const KEY_REPORT_SPOOL_MAX_BYTES: &str = "supervision.report-spool-max-bytes";
/// `supervision.report-spool-dir`: where the spool files live.
pub const KEY_REPORT_SPOOL_DIR: &str = "supervision.report-spool-dir";
/// `supervision.heartbeat-interval`: how often a runner sends a heartbeat.
pub const KEY_HEARTBEAT_INTERVAL: &str = "supervision.heartbeat-interval";
/// `supervision.stale-after`: how long after its last heartbeat a runner is
/// stale.
pub const KEY_STALE_AFTER: &str = "supervision.stale-after";

/// `supervision.report-spool-retention`: how old an undelivered spool of a
/// terminal session must be before rehydration removes it (manager decision
/// 2026-11-26, not yet seen by the operator).
pub const KEY_REPORT_SPOOL_RETENTION: &str = "supervision.report-spool-retention";

/// The runner flag that gives the runner its execution epoch. Not a
/// configuration key: the epoch is the launch's, read from its consumed
/// launch fence (§3.1 rule 4).
pub const FLAG_EXECUTION_EPOCH: &str = "--execution-epoch";
/// The runner flag that gives the runner the execution id of its launch's
/// allocation, which it writes to its manifest beside the epoch so that a
/// supervisor that lost its memory can tell the execution the obligation
/// published (§4 step 3; milestone M4, deliverable 4). Not a configuration
/// key either.
pub const FLAG_EXECUTION_ID: &str = "--execution-id";
/// The runner flag naming where the runner writes its manifest. For a
/// supervised launch the daemon passes the stable per-session default path
/// and records it as the obligation's `runner_manifest_id` (§4, operator
/// decision 2026-12-06, requirement 1).
pub const FLAG_RUNNER_MANIFEST: &str = "--runner-manifest";
/// The runner flag naming the daemon's stable task-manager socket, whose path
/// does not depend on the daemon's process id; a supervised runner reconnects
/// to it (§4, operator decision 2026-12-06, requirement 2). Not a
/// configuration key: the address is the launching daemon's.
pub const FLAG_DAEMON_SOCKET: &str = "--daemon-socket";

/// What a supervised launch hands its runner beyond the `[supervision]`
/// settings ([`RunnerSupervisionSettings::runner_args_for_execution`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisedRunner<'a> {
    /// The epoch of the consumed launch fence.
    pub execution_epoch: u64,
    /// The execution id of the launch's allocation.
    pub execution_id: &'a str,
    /// Where the runner writes its manifest, which the obligation records.
    pub runner_manifest: &'a Path,
    /// The daemon's stable task-manager socket, when the daemon serves one.
    pub daemon_socket: Option<&'a Path>,
}
/// The runner flag of [`KEY_REPORT_SPOOL`].
pub const FLAG_REPORT_SPOOL: &str = "--report-spool";
/// The runner flag of [`KEY_REPORT_SPOOL_MAX_BYTES`].
pub const FLAG_REPORT_SPOOL_MAX_BYTES: &str = "--report-spool-max-bytes";
/// The runner flag of [`KEY_REPORT_SPOOL_DIR`].
pub const FLAG_REPORT_SPOOL_DIR: &str = "--report-spool-dir";
/// The runner flag of [`KEY_HEARTBEAT_INTERVAL`].
pub const FLAG_HEARTBEAT_INTERVAL: &str = "--heartbeat-interval";

/// The spool's size cap when [`KEY_REPORT_SPOOL_MAX_BYTES`] sets none.
pub const DEFAULT_REPORT_SPOOL_MAX_BYTES: u64 = 64 * 1024;

/// The smallest spool cap accepted: one report always fits whatever the cap
/// (§3.3, "Spool"), so a smaller cap would only say less than it seems to.
pub const MIN_REPORT_SPOOL_MAX_BYTES: u64 = 4 * 1024;

/// The largest spool cap accepted: the spool holds the latest reports of one
/// runner, never a log, and lives in the runtime directory (often a tmpfs).
pub const MAX_REPORT_SPOOL_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// The retention of an undelivered spool when
/// [`KEY_REPORT_SPOOL_RETENTION`] sets none: 7 days.
pub const DEFAULT_REPORT_SPOOL_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The shortest spool retention accepted: an hour, so a spool whose daemon is
/// merely restarting is never taken for an abandoned one.
pub const MIN_REPORT_SPOOL_RETENTION: Duration = Duration::from_secs(60 * 60);

/// The longest spool retention accepted: a year.
pub const MAX_REPORT_SPOOL_RETENTION: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// The shortest heartbeat interval accepted.
pub const MIN_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

/// The longest heartbeat interval accepted: three of them stay inside the
/// 120-second salvage window (§3.3 rule 2).
pub const MAX_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

/// The longest stale threshold accepted: a stale runner must still be one that
/// may reconnect during salvage, so the threshold stays inside the 120-second
/// `reattach_window` (§3.3 rule 2).
pub const MAX_STALE_AFTER: Duration = Duration::from_secs(119);

/// A value of one of the keys above that was not used, and why; the default
/// stood in its place. It names the key and the value, which never holds a
/// secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingWarning {
    /// The dotted key.
    pub key: &'static str,
    /// The value as configured, rendered.
    pub value: String,
    /// Why it was not used.
    pub reason: String,
}

impl std::fmt::Display for SettingWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ignoring {} = {}: {}; the default stands",
            self.key, self.value, self.reason
        )
    }
}

/// The resolved values of the runner keys; see the [module docs](self).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerSupervisionSettings {
    /// Whether the runner spools its reports ([`KEY_REPORT_SPOOL`]).
    pub report_spool: bool,
    /// The spool's cap in bytes ([`KEY_REPORT_SPOOL_MAX_BYTES`]).
    pub report_spool_max_bytes: u64,
    /// The spool directory; `None` puts the spool beside the runner manifest
    /// ([`KEY_REPORT_SPOOL_DIR`]).
    pub report_spool_dir: Option<PathBuf>,
    /// How often the runner sends a heartbeat ([`KEY_HEARTBEAT_INTERVAL`]).
    pub heartbeat_interval: Duration,
    /// How long after its last stored heartbeat a runner is stale
    /// ([`KEY_STALE_AFTER`]).
    pub stale_after: Duration,
    /// How old an undelivered spool of a terminal session must be before
    /// rehydration removes it ([`KEY_REPORT_SPOOL_RETENTION`]).
    pub report_spool_retention: Duration,
}

impl Default for RunnerSupervisionSettings {
    fn default() -> Self {
        Self {
            report_spool: false,
            report_spool_max_bytes: DEFAULT_REPORT_SPOOL_MAX_BYTES,
            report_spool_dir: None,
            heartbeat_interval: RUNNER_HEARTBEAT_INTERVAL,
            stale_after: stale_after_default(RUNNER_HEARTBEAT_INTERVAL),
            report_spool_retention: DEFAULT_REPORT_SPOOL_RETENTION,
        }
    }
}

/// Three missed heartbeats of `interval` (§3.3 rule 2).
fn stale_after_default(interval: Duration) -> Duration {
    interval.saturating_mul(RUNNER_MISSED_HEARTBEATS_BEFORE_STALE)
}

impl RunnerSupervisionSettings {
    /// The values the host configuration `config` (the merged document of the
    /// host's own layers, as `ah`'s `load_host_config` resolves it) sets, with
    /// a warning for each value that was not used.
    #[must_use]
    pub fn from_host_config(config: &serde_json::Value) -> (Self, Vec<SettingWarning>) {
        let section = config.get("supervision");
        let value = |name: &str| section.and_then(|section| section.get(name));
        let mut warnings = Vec::new();
        let mut settings = Self::default();

        if let Some(raw) = value("report-spool") {
            match parse_bool(raw) {
                Ok(enabled) => settings.report_spool = enabled,
                Err(reason) => warnings.push(warning(KEY_REPORT_SPOOL, raw, reason)),
            }
        }
        if let Some(raw) = value("report-spool-max-bytes") {
            match parse_max_bytes(raw) {
                Ok(bytes) => settings.report_spool_max_bytes = bytes,
                Err(reason) => warnings.push(warning(KEY_REPORT_SPOOL_MAX_BYTES, raw, reason)),
            }
        }
        if let Some(raw) = value("report-spool-dir") {
            match parse_dir(raw) {
                Ok(dir) => settings.report_spool_dir = Some(dir),
                Err(reason) => warnings.push(warning(KEY_REPORT_SPOOL_DIR, raw, reason)),
            }
        }
        if let Some(raw) = value("heartbeat-interval") {
            match parse_heartbeat_interval(raw) {
                Ok(interval) => settings.heartbeat_interval = interval,
                Err(reason) => warnings.push(warning(KEY_HEARTBEAT_INTERVAL, raw, reason)),
            }
        }
        settings.stale_after = stale_after_default(settings.heartbeat_interval);
        if let Some(raw) = value("stale-after") {
            match parse_stale_after(raw, settings.heartbeat_interval) {
                Ok(stale_after) => settings.stale_after = stale_after,
                Err(reason) => warnings.push(warning(KEY_STALE_AFTER, raw, reason)),
            }
        }
        if let Some(raw) = value("report-spool-retention") {
            match parse_retention(raw) {
                Ok(retention) => settings.report_spool_retention = retention,
                Err(reason) => warnings.push(warning(KEY_REPORT_SPOOL_RETENTION, raw, reason)),
            }
        }
        (settings, warnings)
    }

    /// The values a runner was started with: its flags, as `ah agent record`
    /// parsed them. The flags are written by [`Self::runner_args`]; a flag that
    /// is malformed or out of bounds (a runner started by hand) is reported and
    /// its default kept, exactly as a malformed key is.
    #[must_use]
    pub fn from_runner_flags(
        report_spool: bool,
        report_spool_max_bytes: Option<u64>,
        report_spool_dir: Option<&Path>,
        heartbeat_interval: Option<&str>,
    ) -> (Self, Vec<SettingWarning>) {
        let mut config = serde_json::Map::new();
        config.insert("report-spool".into(), serde_json::Value::Bool(report_spool));
        if let Some(bytes) = report_spool_max_bytes {
            config.insert("report-spool-max-bytes".into(), bytes.into());
        }
        if let Some(dir) = report_spool_dir {
            config.insert(
                "report-spool-dir".into(),
                dir.to_string_lossy().into_owned().into(),
            );
        }
        if let Some(interval) = heartbeat_interval {
            config.insert("heartbeat-interval".into(), interval.into());
        }
        Self::from_host_config(&serde_json::json!({ "supervision": config }))
    }

    /// The runner flags that hand these values, and `execution_epoch`, to a
    /// runner (`ah agent record`). The stale threshold and the spool retention
    /// are the daemon's own and have no flag.
    #[must_use]
    pub fn runner_args(&self, execution_epoch: Option<u64>) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(epoch) = execution_epoch {
            args.push(FLAG_EXECUTION_EPOCH.to_string());
            args.push(epoch.to_string());
        }
        args.push(FLAG_HEARTBEAT_INTERVAL.to_string());
        args.push(format!("{}s", self.heartbeat_interval.as_secs()));
        if self.report_spool {
            args.push(FLAG_REPORT_SPOOL.to_string());
            args.push(FLAG_REPORT_SPOOL_MAX_BYTES.to_string());
            args.push(self.report_spool_max_bytes.to_string());
            if let Some(dir) = &self.report_spool_dir {
                args.push(FLAG_REPORT_SPOOL_DIR.to_string());
                args.push(dir.to_string_lossy().into_owned());
            }
        }
        args
    }

    /// [`Self::runner_args`] for a supervised launch that published its
    /// execution: the epoch, then the execution id ([`FLAG_EXECUTION_ID`]),
    /// then the settings.
    #[must_use]
    pub fn runner_args_for_execution(&self, runner: &SupervisedRunner<'_>) -> Vec<String> {
        let mut args = self.runner_args(Some(runner.execution_epoch));
        // After the epoch's flag and value, which `runner_args` puts first.
        let mut execution = vec![
            FLAG_EXECUTION_ID.to_string(),
            runner.execution_id.to_string(),
            FLAG_RUNNER_MANIFEST.to_string(),
            runner.runner_manifest.to_string_lossy().into_owned(),
        ];
        if let Some(socket) = runner.daemon_socket {
            execution.push(FLAG_DAEMON_SOCKET.to_string());
            execution.push(socket.to_string_lossy().into_owned());
        }
        args.splice(2..2, execution);
        args
    }

    /// The spool directory of a runner whose manifest is `manifest`: the
    /// configured directory, else the manifest's own. `None` when the spool is
    /// off, or neither is known.
    #[must_use]
    pub fn spool_dir(&self, manifest: Option<&Path>) -> Option<PathBuf> {
        if !self.report_spool {
            return None;
        }
        self.report_spool_dir
            .clone()
            .or_else(|| manifest.and_then(Path::parent).map(Path::to_path_buf))
    }
}

fn warning(
    key: &'static str,
    raw: &serde_json::Value,
    reason: impl Into<String>,
) -> SettingWarning {
    SettingWarning {
        key,
        value: raw.to_string(),
        reason: reason.into(),
    }
}

/// A boolean: only a JSON boolean, or the string `"true"`/`"false"` that
/// `ah config set` writes for a key the schema does not describe.
fn parse_bool(raw: &serde_json::Value) -> Result<bool, String> {
    match raw {
        serde_json::Value::Bool(value) => Ok(*value),
        serde_json::Value::String(text) => match text.trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err("not a boolean".to_string()),
        },
        _ => Err("not a boolean".to_string()),
    }
}

/// A whole number, given as a number or as a string holding one.
fn parse_u64(raw: &serde_json::Value) -> Result<u64, String> {
    match raw {
        serde_json::Value::Number(number) => {
            number.as_u64().ok_or_else(|| "not a non-negative whole number".to_string())
        }
        serde_json::Value::String(text) => {
            text.trim().parse().map_err(|_| "not a non-negative whole number".to_string())
        }
        _ => Err("not a non-negative whole number".to_string()),
    }
}

fn parse_max_bytes(raw: &serde_json::Value) -> Result<u64, String> {
    let bytes = parse_u64(raw)?;
    if !(MIN_REPORT_SPOOL_MAX_BYTES..=MAX_REPORT_SPOOL_MAX_BYTES).contains(&bytes) {
        return Err(format!(
            "outside {MIN_REPORT_SPOOL_MAX_BYTES}..={MAX_REPORT_SPOOL_MAX_BYTES} bytes"
        ));
    }
    Ok(bytes)
}

/// An absolute directory: a relative one would resolve against whatever
/// directory each runner happens to run in.
fn parse_dir(raw: &serde_json::Value) -> Result<PathBuf, String> {
    let serde_json::Value::String(text) = raw else {
        return Err("not a path".to_string());
    };
    let path = PathBuf::from(text.trim());
    if !path.is_absolute() {
        return Err("not an absolute path".to_string());
    }
    Ok(path)
}

/// A duration in the configuration syntax (`5s`, `1m`, a bare number of
/// seconds): whole seconds.
fn parse_duration(raw: &serde_json::Value) -> Result<Duration, String> {
    match raw {
        serde_json::Value::String(text) => ah_config_types::duration::parse_config_duration(text)
            .map_err(|error| error.to_string()),
        serde_json::Value::Number(number) => number
            .as_u64()
            .map(Duration::from_secs)
            .ok_or_else(|| "not a whole number of seconds".to_string()),
        _ => Err("not a duration".to_string()),
    }
}

fn parse_heartbeat_interval(raw: &serde_json::Value) -> Result<Duration, String> {
    let interval = parse_duration(raw)?;
    if !(MIN_HEARTBEAT_INTERVAL..=MAX_HEARTBEAT_INTERVAL).contains(&interval) {
        return Err(format!(
            "outside {}s..={}s",
            MIN_HEARTBEAT_INTERVAL.as_secs(),
            MAX_HEARTBEAT_INTERVAL.as_secs()
        ));
    }
    Ok(interval)
}

/// At least two heartbeat intervals (one missed heartbeat never makes a runner
/// stale) and inside the salvage window.
fn parse_stale_after(raw: &serde_json::Value, interval: Duration) -> Result<Duration, String> {
    let stale_after = parse_duration(raw)?;
    let floor = interval.saturating_mul(2);
    if stale_after < floor || stale_after > MAX_STALE_AFTER {
        return Err(format!(
            "outside {}s..={}s (two heartbeat intervals to the salvage window)",
            floor.as_secs(),
            MAX_STALE_AFTER.as_secs()
        ));
    }
    Ok(stale_after)
}

fn parse_retention(raw: &serde_json::Value) -> Result<Duration, String> {
    let retention = parse_duration(raw)?;
    if !(MIN_REPORT_SPOOL_RETENTION..=MAX_REPORT_SPOOL_RETENTION).contains(&retention) {
        return Err("outside 1h..=365d".to_string());
    }
    Ok(retention)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Unset, every key has the default §3.3 states: no spool, a 64 KiB cap,
    /// a heartbeat every 5 s, stale after three missed (15 s).
    #[test]
    fn the_defaults_are_those_of_the_operator_decision() {
        let (settings, warnings) = RunnerSupervisionSettings::from_host_config(&json!({}));
        assert!(warnings.is_empty());
        assert_eq!(settings, RunnerSupervisionSettings::default());
        assert!(!settings.report_spool);
        assert_eq!(settings.report_spool_max_bytes, 64 * 1024);
        assert_eq!(settings.heartbeat_interval, Duration::from_secs(5));
        assert_eq!(settings.stale_after, Duration::from_secs(15));
        assert_eq!(
            settings.report_spool_retention,
            Duration::from_secs(7 * 86_400)
        );
        assert_eq!(
            settings.spool_dir(Some(Path::new("/run/ah/runners/s.json"))),
            None
        );
    }

    #[test]
    fn each_key_is_read_from_the_supervision_section() {
        let (settings, warnings) = RunnerSupervisionSettings::from_host_config(&json!({
            "supervision": {
                "report-spool": true,
                "report-spool-max-bytes": 8192,
                "report-spool-dir": "/var/tmp/ah-spool",
                "heartbeat-interval": "2s",
                "stale-after": "9s",
                "report-spool-retention": "2d",
            }
        }));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            settings.report_spool_retention,
            Duration::from_secs(2 * 86_400)
        );
        assert!(settings.report_spool);
        assert_eq!(settings.report_spool_max_bytes, 8192);
        assert_eq!(
            settings.report_spool_dir.as_deref(),
            Some(Path::new("/var/tmp/ah-spool"))
        );
        assert_eq!(settings.heartbeat_interval, Duration::from_secs(2));
        assert_eq!(settings.stale_after, Duration::from_secs(9));
        assert_eq!(
            settings.spool_dir(Some(Path::new("/run/ah/runners/s.json"))).as_deref(),
            Some(Path::new("/var/tmp/ah-spool"))
        );
    }

    /// The strings `ah config set` writes for a key the schema does not
    /// describe are read too.
    #[test]
    fn strings_written_by_config_set_are_accepted() {
        let (settings, warnings) = RunnerSupervisionSettings::from_host_config(&json!({
            "supervision": { "report-spool": "true", "report-spool-max-bytes": "4096" }
        }));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(settings.report_spool);
        assert_eq!(settings.report_spool_max_bytes, 4096);
    }

    /// The stale threshold follows the interval unless it is set: three
    /// missed heartbeats.
    #[test]
    fn the_stale_threshold_defaults_to_three_intervals() {
        let (settings, _) = RunnerSupervisionSettings::from_host_config(&json!({
            "supervision": { "heartbeat-interval": "4s" }
        }));
        assert_eq!(settings.stale_after, Duration::from_secs(12));
    }

    /// Every malformed or out-of-bounds value is named, and its default stands.
    #[test]
    fn a_bad_value_is_reported_and_the_default_stands() {
        let (settings, warnings) = RunnerSupervisionSettings::from_host_config(&json!({
            "supervision": {
                "report-spool": "yes",
                "report-spool-max-bytes": 10,
                "report-spool-dir": "relative/dir",
                "heartbeat-interval": "90s",
                "stale-after": "6s",
                "report-spool-retention": "5m",
            }
        }));
        assert_eq!(settings, RunnerSupervisionSettings::default());
        let keys: Vec<_> = warnings.iter().map(|warning| warning.key).collect();
        assert_eq!(
            keys,
            vec![
                KEY_REPORT_SPOOL,
                KEY_REPORT_SPOOL_MAX_BYTES,
                KEY_REPORT_SPOOL_DIR,
                KEY_HEARTBEAT_INTERVAL,
                KEY_STALE_AFTER,
                KEY_REPORT_SPOOL_RETENTION,
            ]
        );
        assert!(warnings[4].to_string().contains("supervision.stale-after"));
        // Inside the salvage window only.
        let (_, warnings) = RunnerSupervisionSettings::from_host_config(&json!({
            "supervision": { "stale-after": "2m" }
        }));
        assert_eq!(warnings.len(), 1);
    }

    /// What the daemon passes is what the runner reads back: the flags round
    /// trip, and the epoch travels only as its own flag.
    #[test]
    fn the_runner_flags_round_trip() {
        let settings = RunnerSupervisionSettings {
            report_spool: true,
            report_spool_max_bytes: 9000,
            report_spool_dir: Some(PathBuf::from("/var/tmp/ah-spool")),
            heartbeat_interval: Duration::from_secs(2),
            stale_after: Duration::from_secs(20),
            report_spool_retention: DEFAULT_REPORT_SPOOL_RETENTION,
        };
        let args = settings.runner_args(Some(7));
        assert_eq!(
            args,
            vec![
                "--execution-epoch",
                "7",
                "--heartbeat-interval",
                "2s",
                "--report-spool",
                "--report-spool-max-bytes",
                "9000",
                "--report-spool-dir",
                "/var/tmp/ah-spool",
            ]
        );
        let (read, warnings) = RunnerSupervisionSettings::from_runner_flags(
            true,
            Some(9000),
            Some(Path::new("/var/tmp/ah-spool")),
            Some("2s"),
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        // The stale threshold is the daemon's and is not handed over.
        assert_eq!(
            read,
            RunnerSupervisionSettings {
                stale_after: Duration::from_secs(6),
                ..settings.clone()
            }
        );
        // The execution id, the manifest path and the daemon's socket travel
        // after the epoch, each as its own flag; without a socket none is
        // passed.
        let runner = SupervisedRunner {
            execution_epoch: 7,
            execution_id: "exec-1",
            runner_manifest: Path::new("/run/user/1/ah/runners/s.json"),
            daemon_socket: Some(Path::new("/home/u/.ah/run/task-manager/task-manager.sock")),
        };
        assert_eq!(
            settings.runner_args_for_execution(&runner)[..8],
            [
                "--execution-epoch",
                "7",
                "--execution-id",
                "exec-1",
                "--runner-manifest",
                "/run/user/1/ah/runners/s.json",
                "--daemon-socket",
                "/home/u/.ah/run/task-manager/task-manager.sock",
            ]
        );
        let no_socket = settings.runner_args_for_execution(&SupervisedRunner {
            daemon_socket: None,
            ..runner
        });
        assert!(!no_socket.iter().any(|arg| arg == FLAG_DAEMON_SOCKET));
        assert_eq!(no_socket[6], "--heartbeat-interval");
        // The spool off, nothing about it is passed.
        let off = RunnerSupervisionSettings::default().runner_args(None);
        assert_eq!(off, vec!["--heartbeat-interval", "5s"]);
    }
}

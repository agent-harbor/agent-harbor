// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The doctor's launch gate (`specs/Cloud-VM-AWS-Account-Contract.md`,
//! AWC-AREQ6 and "The doctor" → "The launch gate").
//!
//! `ah cloud aws doctor` stores its last result in
//! `<state>/cloud/aws/doctor/last-result.json` ([`save_result`]). A real
//! launch ([`LaunchGate`], set by the host's configuration reader only when
//! no EC2 endpoint override is configured) reads it before any AWS call and
//! is refused when there is no result, when it is older than
//! `doctor.max_age`, when a check failed, when the host's `[cloud.aws]`
//! configuration changed since it was taken, or when it was taken against
//! endpoint overrides (a recording or stand-in, not the account). Each reason
//! has a name ([`GateBlock::name`]); a launch proceeds anyway only when the
//! operator names every reason that blocks it ([`DoctorOverride`]), once,
//! and the override is appended to `<state>/cloud/aws/doctor/overrides.jsonl`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::aws_doctor::DoctorReport;

/// The doctor's state directory under the state root.
const DOCTOR_SUBDIR: [&str; 3] = ["cloud", "aws", "doctor"];

/// The last result's file name in the doctor's directory.
pub const LAST_RESULT_FILE: &str = "last-result.json";

/// The override log's file name in the doctor's directory.
pub const OVERRIDE_LOG_FILE: &str = "overrides.jsonl";

/// `doctor.max_age` when none is configured: 7 days (the contract's
/// parameter table).
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The doctor's default directory: `<state>/cloud/aws/doctor`, beside the
/// run ledgers; `None` when the platform has no state directory.
pub fn default_doctor_dir() -> Option<PathBuf> {
    let mut dir = ah_domain_types::workspace::ah_state_base_dir()?;
    for part in DOCTOR_SUBDIR {
        dir.push(part);
    }
    Some(dir)
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn open_private(path: &Path, append: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    if append {
        options.append(true).create(true);
    } else {
        options.write(true).create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

/// Store `report` as the last result in `dir` (created `0700`, the file
/// `0600`), replacing the previous one atomically (a temporary file renamed
/// over it), so a reader never sees half a result.
pub fn save_result(dir: &Path, report: &DoctorReport) -> std::io::Result<PathBuf> {
    create_private_dir(dir)?;
    let text = serde_json::to_string_pretty(report).map_err(std::io::Error::other)?;
    let path = dir.join(LAST_RESULT_FILE);
    let tmp = dir.join(format!("{LAST_RESULT_FILE}.{}.tmp", std::process::id()));
    {
        let mut file = open_private(&tmp, false)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// The last result stored in `dir`; `Ok(None)` when there is none.
pub fn load_result(dir: &Path) -> Result<Option<DoctorReport>, String> {
    let path = dir.join(LAST_RESULT_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("{} does not parse: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} cannot be read: {e}", path.display())),
    }
}

/// The gate a real launch passes before any AWS call. Set on the adapter's
/// configuration (`AwsEc2Config::launch_gate`) by the host's configuration
/// reader; `None` (the default, and every test or mock-cloud lane that
/// points EC2 at an endpoint override) applies no gate.
#[derive(Debug, Clone)]
pub struct LaunchGate {
    /// Where the doctor's last result and the override log are
    /// ([`default_doctor_dir`]); `None` when the platform has no state
    /// directory, which refuses every launch (there can be no result).
    pub dir: Option<PathBuf>,
    /// `doctor.max_age`.
    pub max_age: Duration,
    /// The fingerprint of the host's `[cloud.aws]` configuration the launch
    /// uses; a result taken for another configuration does not admit it.
    pub config_fingerprint: String,
    /// Refuse a result any of whose checks ran against an endpoint override
    /// (a recording, not the account). `true` for every real launch; only a
    /// test of the gate itself, whose doctor ran against recordings, turns it
    /// off.
    pub require_live: bool,
}

/// Why the gate refuses a launch. Each has a stable name an override must
/// state ([`Self::name`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateBlock {
    /// No result is stored (`missing`).
    Missing,
    /// The stored result cannot be read (`unreadable`).
    Unreadable(String),
    /// The last result is older than `doctor.max_age` (`stale`).
    Stale {
        /// When the doctor ran.
        checked_at: String,
        /// `doctor.max_age`.
        max_age: Duration,
    },
    /// The last result's check failed (named by the check's id).
    Failed {
        /// The check's id (`credential-source`, …).
        check: String,
        /// The check's summary.
        summary: String,
    },
    /// The host's `[cloud.aws]` configuration changed since the doctor ran
    /// (`config-changed`).
    ConfigChanged,
    /// The result's checks ran against endpoint overrides, not the account
    /// (`recorded`).
    Recorded,
}

impl GateBlock {
    /// The name an override states to proceed past this reason.
    pub fn name(&self) -> String {
        match self {
            Self::Missing => "missing".into(),
            Self::Unreadable(_) => "unreadable".into(),
            Self::Stale { .. } => "stale".into(),
            Self::Failed { check, .. } => check.clone(),
            Self::ConfigChanged => "config-changed".into(),
            Self::Recorded => "recorded".into(),
        }
    }

    /// A sentence for the refusal.
    pub fn describe(&self) -> String {
        match self {
            Self::Missing => "no `ah cloud aws doctor` result is stored".into(),
            Self::Unreadable(e) => format!("the last doctor result cannot be read: {e}"),
            Self::Stale {
                checked_at,
                max_age,
            } => format!(
                "the last doctor result ({checked_at}) is older than doctor.max_age ({} days)",
                max_age.as_secs() / 86_400
            ),
            Self::Failed { check, summary } => {
                format!("the last doctor result failed `{check}`: {summary}")
            }
            Self::ConfigChanged => {
                "the host's [cloud.aws] configuration changed since the doctor ran".into()
            }
            Self::Recorded => "the last doctor result was taken against endpoint overrides \
                 (recordings or stand-ins), not the account"
                .into(),
        }
    }
}

/// What blocks a launch under `gate` at `now`; empty when it may proceed.
pub fn gate_blocks(gate: &LaunchGate, now: DateTime<Utc>) -> Vec<GateBlock> {
    let Some(dir) = &gate.dir else {
        return vec![GateBlock::Missing];
    };
    let report = match load_result(dir) {
        Ok(Some(report)) => report,
        Ok(None) => return vec![GateBlock::Missing],
        Err(e) => return vec![GateBlock::Unreadable(e)],
    };
    let mut blocks = Vec::new();
    let checked_at = DateTime::parse_from_rfc3339(&report.checked_at)
        .map(|t| t.with_timezone(&Utc))
        .ok();
    let max_age = chrono::Duration::from_std(gate.max_age).unwrap_or(chrono::Duration::MAX);
    // A time that does not parse, or one in the future, is treated as stale:
    // nothing proves the result is recent.
    let fresh = checked_at.is_some_and(|at| at <= now && now - at <= max_age);
    if !fresh {
        blocks.push(GateBlock::Stale {
            checked_at: report.checked_at.clone(),
            max_age: gate.max_age,
        });
    }
    for check in report.checks.iter().filter(|c| c.verdict.is_failure()) {
        blocks.push(GateBlock::Failed {
            check: check.id.clone(),
            summary: check.summary.clone(),
        });
    }
    if report.config_fingerprint != gate.config_fingerprint {
        blocks.push(GateBlock::ConfigChanged);
    }
    if gate.require_live && !report.live {
        blocks.push(GateBlock::Recorded);
    }
    blocks
}

/// An operator's override of the gate for one launch: the names of the
/// reasons ([`GateBlock::name`]) it proceeds past. Shared by every adapter
/// cloned from the one it was set on, and consumed by the first launch it
/// admits, so it never admits a second launch.
#[derive(Debug, Clone, Default)]
pub struct DoctorOverride {
    names: Arc<Mutex<Option<Vec<String>>>>,
}

impl DoctorOverride {
    /// An override naming `names`; `None` when `names` is empty.
    pub fn new(names: Vec<String>) -> Option<Self> {
        let names: Vec<String> = names
            .into_iter()
            .flat_map(|n| n.split(',').map(|s| s.trim().to_string()).collect::<Vec<_>>())
            .filter(|n| !n.is_empty())
            .collect();
        (!names.is_empty()).then(|| Self {
            names: Arc::new(Mutex::new(Some(names))),
        })
    }

    /// The names, while the override is unused.
    pub fn names(&self) -> Option<Vec<String>> {
        self.names.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Take the names when they cover every one of `blocks`, so the override
    /// is used up; `None` (and the override kept) otherwise.
    fn take_if_covering(&self, blocks: &[GateBlock]) -> Option<Vec<String>> {
        let mut guard = self.names.lock().unwrap_or_else(|p| p.into_inner());
        let covers = guard
            .as_ref()
            .is_some_and(|names| blocks.iter().all(|b| names.contains(&b.name())));
        if covers { guard.take() } else { None }
    }
}

/// Decide a launch under `gate`: `Ok` when nothing blocks it, or when
/// `doctor_override` names every reason that does (the override is then used
/// up and recorded in the override log with `run`); otherwise an error
/// naming each reason, its override name and the remedy.
pub fn check_gate(
    gate: &LaunchGate,
    doctor_override: Option<&DoctorOverride>,
    run: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let blocks = gate_blocks(gate, now);
    if blocks.is_empty() {
        return Ok(());
    }
    if let Some(names) = doctor_override.and_then(|o| o.take_if_covering(&blocks)) {
        let record = serde_json::json!({
            "v": 1,
            "at": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "run": run,
            "overridden": names,
            "blocks": blocks.iter().map(|b| serde_json::json!({
                "name": b.name(),
                "reason": b.describe(),
            })).collect::<Vec<_>>(),
        });
        let recorded = gate
            .dir
            .as_deref()
            .ok_or_else(|| "no state directory".to_string())
            .and_then(|dir| {
                create_private_dir(dir).map_err(|e| e.to_string())?;
                let mut file =
                    open_private(&dir.join(OVERRIDE_LOG_FILE), true).map_err(|e| e.to_string())?;
                file.write_all(format!("{record}\n").as_bytes()).map_err(|e| e.to_string())?;
                file.sync_data().map_err(|e| e.to_string())
            });
        // An override that cannot be recorded does not admit the launch:
        // the contract requires the record.
        if let Err(e) = recorded {
            return Err(format!(
                "the doctor gate override could not be recorded ({e}); the launch is refused"
            ));
        }
        tracing::warn!(
            run = run.unwrap_or("-"),
            overridden = ?record["overridden"],
            "the launch proceeds past the `ah cloud aws doctor` gate by the operator's override"
        );
        return Ok(());
    }
    let reasons: Vec<String> = blocks
        .iter()
        .map(|b| format!("{} (override name `{}`)", b.describe(), b.name()))
        .collect();
    Err(format!(
        "the AWS launch is refused by the doctor gate (AWC-AREQ6) before any AWS call: {}. To fix \
         it, run `ah cloud aws doctor` on this host and fix what it reports until it passes; a \
         daemon (REST or operations worker) launch takes no override. Only an `ah agent start` \
         launch can be overridden, for that one launch, by naming every reason: \
         --aws-doctor-override {}",
        reasons.join("; "),
        blocks.iter().map(GateBlock::name).collect::<Vec<_>>().join(",")
    ))
}

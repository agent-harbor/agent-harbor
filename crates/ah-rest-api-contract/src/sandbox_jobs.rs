// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire types for the direct (no-agent) sandbox-job endpoints.
//!
//! Normative specification: `specs/REST-Service/Direct-Sandbox-Launch.md`.
//! These types are shared by the REST server, the `ah sandbox
//! --via-daemon` client path, and tests. Everything here is plain data plus
//! the pure validation / label-derivation rules the spec states, so a client
//! and the server can never disagree about them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Prefix of every server-assigned sandbox-job id.
pub const SANDBOX_JOB_ID_PREFIX: &str = "sbj_";
/// Schema tag carried by every capability manifest.
pub const CAPABILITY_MANIFEST_SCHEMA: &str = "ah.sandbox.capabilities/v1";
/// Maximum size of the `stdin` payload of a launch request.
pub const MAX_STDIN_BYTES: usize = 1024 * 1024;
/// Maximum number of labels on a job.
pub const MAX_LABELS: usize = 64;
/// Maximum length of a label value.
pub const MAX_LABEL_VALUE_LEN: usize = 256;

/// Where a sandbox job runs.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord,
)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxSubstrate {
    /// `ah sandbox` on the serving host. (`Default` exists only so
    /// request structs can be built with `..Default::default()`; the wire field
    /// is required.)
    #[default]
    LocalSandbox,
    /// A local VM (GOSTI-backed, AH1).
    Vm,
    /// A cloud VM (GOSTI cloud backends, AH1 + AH6).
    CloudVm,
}

impl SandboxSubstrate {
    /// All substrates, in manifest order.
    pub const ALL: [SandboxSubstrate; 3] = [Self::LocalSandbox, Self::Vm, Self::CloudVm];

    /// The spec's wire spelling (`local-sandbox`, `vm`, `cloud-vm`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalSandbox => "local-sandbox",
            Self::Vm => "vm",
            Self::CloudVm => "cloud-vm",
        }
    }
}

impl std::fmt::Display for SandboxSubstrate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SandboxSubstrate {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL.into_iter().find(|sub| sub.as_str() == s).ok_or_else(|| {
            format!("unknown substrate '{s}' (expected local-sandbox, vm or cloud-vm)")
        })
    }
}

/// Lifecycle state of a sandbox job (spec § Lifecycle).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SandboxJobState {
    /// Ledger entry written; substrate resource not created yet.
    Pending,
    /// Substrate resource being created / process being spawned.
    Starting,
    /// Process alive.
    Running,
    /// Process exited on its own; substrate freed.
    Exited,
    /// Launch failed; substrate freed.
    Failed,
    /// Teardown in progress.
    Destroying,
    /// All resources freed (tombstone).
    Destroyed,
}

impl SandboxJobState {
    /// Whether the job's substrate resources are (or are being) freed and the
    /// process can no longer run.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Exited | Self::Failed | Self::Destroyed)
    }

    /// Whether this record is a tombstone.
    pub fn is_tombstone(self) -> bool {
        self == Self::Destroyed
    }

    /// The GARM `InstanceStatus` a stateless provider reports for this state.
    /// `None` means the instance is gone (GARM treats it as deleted).
    pub fn garm_status(self) -> Option<&'static str> {
        match self {
            Self::Pending => Some("pending_create"),
            Self::Starting => Some("creating"),
            Self::Running => Some("running"),
            Self::Exited => Some("stopped"),
            Self::Failed => Some("error"),
            Self::Destroying => Some("deleting"),
            Self::Destroyed => None,
        }
    }

    /// Wire spelling (matches the serde representation).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Failed => "failed",
            Self::Destroying => "destroying",
            Self::Destroyed => "destroyed",
        }
    }
}

impl std::str::FromStr for SandboxJobState {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        [
            Self::Pending,
            Self::Starting,
            Self::Running,
            Self::Exited,
            Self::Failed,
            Self::Destroying,
            Self::Destroyed,
        ]
        .into_iter()
        .find(|state| state.as_str() == s)
        .ok_or_else(|| format!("unknown sandbox job state '{s}'"))
    }
}

/// Why a job left `running` (spec § Lifecycle).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SandboxTerminationReason {
    /// The process exited by itself.
    Completed,
    /// `DELETE` by a client.
    Destroyed,
    /// The TTL (`expiresAt`) elapsed.
    TtlExpired,
    /// No output for `idleTimeoutSeconds`.
    IdleTimeout,
    /// The substrate could not create the job.
    LaunchFailed,
    /// Startup reconcile chose FREE (R4).
    ServerRestart,
    /// Torn down through a cleanup token / orphan reaper.
    Reaped,
}

/// The non-interactive subset of the `ah sandbox` options a job may set.
///
/// Every field maps 1:1 onto an `ah sandbox` flag; see
/// [`SandboxJobOptions::to_cli_args`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxJobOptions {
    /// `--allow-network`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_network: Option<bool>,
    /// `--allow-containers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_containers: Option<bool>,
    /// `--allow-kvm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_kvm: Option<bool>,
    /// `--allow-nested-sandbox`: the job's workload may start its own
    /// sandbox (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31).
    /// Omitted means no.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_nested_sandbox: Option<bool>,
    /// `--memory-max` (e.g. `4G`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_max: Option<String>,
    /// `--memory-high`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_high: Option<String>,
    /// `--pids-max`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pids_max: Option<u32>,
    /// `--cpu-max` (e.g. `"400000 100000"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_max: Option<String>,
    /// `--tmpfs-size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmpfs_size: Option<String>,
    /// Sandbox mode. Only `static` is accepted for jobs; present so a request
    /// that asks for `dynamic` is rejected explicitly instead of silently
    /// ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

impl SandboxJobOptions {
    /// Validate the options for a job (spec § Launch). Returns the offending
    /// field and message on failure.
    pub fn validate(&self) -> Result<(), (String, String)> {
        if let Some(mode) = self.mode.as_deref() {
            if mode != "static" {
                return Err((
                    "sandbox.mode".into(),
                    format!(
                        "sandbox jobs are non-interactive and always run in static mode; '{mode}' is not allowed"
                    ),
                ));
            }
        }
        for (field, value) in [
            ("sandbox.memoryMax", &self.memory_max),
            ("sandbox.memoryHigh", &self.memory_high),
            ("sandbox.cpuMax", &self.cpu_max),
            ("sandbox.tmpfsSize", &self.tmpfs_size),
        ] {
            if let Some(v) = value {
                // Values become single argv elements, never shell text, but a
                // leading '-' would be parsed by clap as a flag.
                if v.is_empty() || v.starts_with('-') || v.len() > 64 {
                    return Err((field.into(), format!("invalid value '{v}'")));
                }
            }
        }
        if self.pids_max == Some(0) {
            return Err(("sandbox.pidsMax".into(), "must be > 0".into()));
        }
        Ok(())
    }

    /// The `ah sandbox` flags equivalent to these options.
    ///
    /// This is THE single translation between the job API and the sandbox
    /// launcher: the daemon's `local-sandbox` substrate uses it to build the
    /// launcher argv, which is what makes the CLI and REST paths identical.
    /// Jobs always get `--mode static --no-escape` (non-interactive, no
    /// supervisor escape hatch).
    pub fn to_cli_args(&self) -> Vec<String> {
        let mut args = vec![
            "--mode".to_string(),
            "static".to_string(),
            "--no-escape".to_string(),
        ];
        let mut push_bool = |flag: &str, v: Option<bool>| {
            if let Some(v) = v {
                args.push(format!("--{flag}"));
                args.push(if v { "yes" } else { "no" }.to_string());
            }
        };
        push_bool("allow-network", self.allow_network);
        push_bool("allow-containers", self.allow_containers);
        push_bool("allow-kvm", self.allow_kvm);
        push_bool("allow-nested-sandbox", self.allow_nested_sandbox);
        let mut push_val = |flag: &str, v: Option<String>| {
            if let Some(v) = v {
                args.push(format!("--{flag}"));
                args.push(v);
            }
        };
        push_val("memory-max", self.memory_max.clone());
        push_val("memory-high", self.memory_high.clone());
        push_val("pids-max", self.pids_max.map(|p| p.to_string()));
        push_val("cpu-max", self.cpu_max.clone());
        push_val("tmpfs-size", self.tmpfs_size.clone());
        args
    }
}

/// `POST /api/v1/sandbox-jobs` request body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSandboxJobRequest {
    /// Caller-assigned name, unique among the tenant's live jobs.
    pub name: String,
    /// Where to run.
    pub substrate: SandboxSubstrate,
    /// argv, executed directly (no shell).
    pub command: Vec<String>,
    /// Text written to the process's stdin, then closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
    /// The complete caller-supplied environment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Host path used as the sandbox workspace; a fresh per-job dir when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    /// Owner tags / filter labels.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// Absolute lifetime; server default when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    /// Destroy after this long without output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_seconds: Option<u64>,
    /// Sandbox options.
    #[serde(default)]
    pub sandbox: SandboxJobOptions,
    /// VM / cloud image (vm, cloud-vm only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Instance flavor (vm, cloud-vm only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flavor: Option<String>,
    /// Start the workspace as a writable branch of an existing starting point
    /// instead of an empty directory. Mutually exclusive with
    /// `working_directory`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_point: Option<StartingPointRequest>,
}

/// Kind of a starting point, in the spelling of the sandbox-job API.
///
/// A launch may ask for `clean-build` or `clean-clone` by repo/ref; `dirty`
/// only appears when a job names a dirty starting point by `snapshotId` and
/// the job record echoes its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxStartingPointKind {
    /// A pristine VCS checkout at a commit.
    CleanClone,
    /// A clean clone plus the project's build command.
    CleanBuild,
    /// Captured from an in-progress working copy.
    Dirty,
}

impl SandboxStartingPointKind {
    /// Wire spelling (matches the serde representation).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CleanClone => "clean-clone",
            Self::CleanBuild => "clean-build",
            Self::Dirty => "dirty",
        }
    }

    /// Kinds a launch may request by repo/ref.
    pub const RESOLVABLE: [SandboxStartingPointKind; 2] = [Self::CleanBuild, Self::CleanClone];
}

impl std::fmt::Display for SandboxStartingPointKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The `startingPoint` member of a launch request (spec § Starting a job
/// from a starting point). Exactly one of two forms:
///
/// - `{ "snapshotId" }` — a specific starting point;
/// - `{ "repo", "ref", "kind" }` — the newest starting point of that kind the
///   server holds for `ref`.
///
/// `maxAgeSeconds` bounds the age of the starting point in either form.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartingPointRequest {
    /// Id of an existing starting point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// Repository the starting point was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Ref (or commit) the starting point is for.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// `clean-build` or `clean-clone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SandboxStartingPointKind>,
    /// Reject a starting point older than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_seconds: Option<u64>,
}

/// A validated [`StartingPointRequest`], by form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartingPointSelector<'a> {
    /// `{ "snapshotId" }`.
    Snapshot { snapshot_id: &'a str },
    /// `{ "repo", "ref", "kind" }`.
    Ref {
        repo: &'a str,
        git_ref: &'a str,
        kind: SandboxStartingPointKind,
    },
}

impl StartingPointRequest {
    /// A request for one specific starting point.
    pub fn snapshot(snapshot_id: impl Into<String>) -> Self {
        Self {
            snapshot_id: Some(snapshot_id.into()),
            ..Default::default()
        }
    }

    /// A request for the newest starting point of `kind` for `git_ref`.
    pub fn for_ref(
        repo: impl Into<String>,
        git_ref: impl Into<String>,
        kind: SandboxStartingPointKind,
    ) -> Self {
        Self {
            repo: Some(repo.into()),
            git_ref: Some(git_ref.into()),
            kind: Some(kind),
            ..Default::default()
        }
    }

    /// Structural validation. Returns `(field, message)` on failure; fields
    /// are spelled `startingPoint.<member>`.
    pub fn validate(&self) -> Result<(), (String, String)> {
        fn check(field: &str, value: &Option<String>) -> Result<(), (String, String)> {
            match value {
                Some(v) if v.is_empty() || v.contains('\0') || v.len() > 4096 => Err((
                    format!("startingPoint.{field}"),
                    "must be a non-empty string of at most 4096 bytes without NUL".into(),
                )),
                _ => Ok(()),
            }
        }
        check("snapshotId", &self.snapshot_id)?;
        check("repo", &self.repo)?;
        check("ref", &self.git_ref)?;
        if self.max_age_seconds == Some(0) {
            return Err(("startingPoint.maxAgeSeconds".into(), "must be > 0".into()));
        }
        if self.snapshot_id.is_some() {
            if self.repo.is_some() || self.git_ref.is_some() || self.kind.is_some() {
                return Err((
                    "startingPoint".into(),
                    "snapshotId is mutually exclusive with repo/ref/kind".into(),
                ));
            }
            return Ok(());
        }
        for (field, missing) in [
            ("repo", self.repo.is_none()),
            ("ref", self.git_ref.is_none()),
            ("kind", self.kind.is_none()),
        ] {
            if missing {
                return Err((
                    format!("startingPoint.{field}"),
                    "required unless snapshotId is given".into(),
                ));
            }
        }
        if let Some(kind) = self.kind {
            if !SandboxStartingPointKind::RESOLVABLE.contains(&kind) {
                return Err((
                    "startingPoint.kind".into(),
                    format!("must be clean-build or clean-clone, got '{kind}'"),
                ));
            }
        }
        Ok(())
    }

    /// The request's form. `None` when [`Self::validate`] would fail.
    pub fn selector(&self) -> Option<StartingPointSelector<'_>> {
        self.validate().ok()?;
        match (&self.snapshot_id, &self.repo, &self.git_ref, self.kind) {
            (Some(snapshot_id), _, _, _) => Some(StartingPointSelector::Snapshot { snapshot_id }),
            (None, Some(repo), Some(git_ref), Some(kind)) => Some(StartingPointSelector::Ref {
                repo,
                git_ref,
                kind,
            }),
            _ => None,
        }
    }

    /// The key a resolution was attempted for, as reported in a
    /// `starting-point-unavailable` problem.
    pub fn key(&self) -> String {
        let mut key = match (&self.snapshot_id, &self.repo, &self.git_ref, self.kind) {
            (Some(id), ..) => format!("snapshotId={id}"),
            (None, repo, git_ref, kind) => format!(
                "repo={} ref={} kind={}",
                repo.as_deref().unwrap_or("?"),
                git_ref.as_deref().unwrap_or("?"),
                kind.map(|k| k.as_str()).unwrap_or("?")
            ),
        };
        if let Some(max_age) = self.max_age_seconds {
            key.push_str(&format!(" maxAgeSeconds={max_age}"));
        }
        key
    }
}

/// The starting point a job's workspace was branched from, as echoed on the
/// job record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedStartingPoint {
    /// Id of the starting point (usable as `startingPoint.snapshotId`).
    pub snapshot_id: String,
    /// Repository it was made from.
    pub repo: String,
    /// The ref it was resolved for, or the ref it records; `None` when unknown.
    #[serde(rename = "ref")]
    pub git_ref: Option<String>,
    pub kind: SandboxStartingPointKind,
    /// Commit the starting point was made at.
    pub source_commit: String,
    /// When the starting point was created.
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Starting-point support advertised in the capability manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartingPointCapability {
    /// Whether `startingPoint` is accepted on `local-sandbox` launches.
    pub supported: bool,
    /// Kinds a launch may request by repo/ref.
    #[serde(default)]
    pub kinds: Vec<SandboxStartingPointKind>,
    /// Why it is unsupported, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Whether `name` is a valid job name (`[A-Za-z0-9._-]{1,128}`, not starting
/// with the id prefix so name/id lookups can never be ambiguous).
pub fn is_valid_job_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(SANDBOX_JOB_ID_PREFIX)
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether `key` is a valid label key (`[a-z0-9._/-]{1,63}`).
pub fn is_valid_label_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 63
        && key.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '/' | '-')
        })
}

/// Whether `key` is a valid environment variable name.
pub fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl CreateSandboxJobRequest {
    /// Structural validation (spec § Launch, § Error model `invalid-request`).
    /// Returns `(field, message)` on the first failure. Substrate availability
    /// and TTL limits are server policy and checked by the server.
    pub fn validate(&self) -> Result<(), (String, String)> {
        if !is_valid_job_name(&self.name) {
            return Err((
                "name".into(),
                "must be 1-128 chars of [A-Za-z0-9._-] and must not start with 'sbj_'".into(),
            ));
        }
        if self.command.is_empty() || self.command[0].is_empty() {
            return Err(("command".into(), "must be a non-empty argv".into()));
        }
        if self.command.iter().any(|a| a.contains('\0')) {
            return Err((
                "command".into(),
                "argv elements must not contain NUL".into(),
            ));
        }
        if let Some(stdin) = &self.stdin {
            if stdin.len() > MAX_STDIN_BYTES {
                return Err((
                    "stdin".into(),
                    format!("must be at most {MAX_STDIN_BYTES} bytes"),
                ));
            }
        }
        for (k, v) in &self.env {
            if !is_valid_env_key(k) || v.contains('\0') {
                return Err((format!("env.{k}"), "invalid environment variable".into()));
            }
        }
        if self.labels.len() > MAX_LABELS {
            return Err(("labels".into(), format!("at most {MAX_LABELS} labels")));
        }
        for (k, v) in &self.labels {
            if !is_valid_label_key(k) || v.len() > MAX_LABEL_VALUE_LEN {
                return Err((format!("labels.{k}"), "invalid label".into()));
            }
        }
        if let Some(dir) = &self.working_directory {
            if !std::path::Path::new(dir).is_absolute() {
                return Err(("workingDirectory".into(), "must be an absolute path".into()));
            }
        }
        if self.ttl_seconds == Some(0) {
            return Err(("ttlSeconds".into(), "must be > 0".into()));
        }
        if self.idle_timeout_seconds == Some(0) {
            return Err(("idleTimeoutSeconds".into(), "must be > 0".into()));
        }
        if let Some(sp) = &self.starting_point {
            sp.validate()?;
        }
        Ok(())
    }

    /// Option combinations the spec rejects as `422 invalid-sandbox-option`
    /// rather than as a malformed body. Returns `(field, message)`.
    pub fn validate_option_combinations(&self) -> Result<(), (String, String)> {
        if self.starting_point.is_some() && self.working_directory.is_some() {
            return Err((
                "startingPoint".into(),
                "is mutually exclusive with workingDirectory".into(),
            ));
        }
        Ok(())
    }
}

/// Host identification carried on each job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxHostInfo {
    pub server_id: String,
    pub os: String,
    pub arch: String,
}

/// Hypermedia links of a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxJobLinks {
    #[serde(rename = "self")]
    pub self_link: String,
    pub logs: String,
}

/// A sandbox job as returned by every endpoint (spec § SandboxJob).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxJob {
    pub id: String,
    pub name: String,
    pub substrate: SandboxSubstrate,
    pub state: SandboxJobState,
    pub termination_reason: Option<SandboxTerminationReason>,
    pub exit_code: Option<i32>,
    /// The job command's OWN exit code, when the substrate could observe it
    /// (spec § Exit codes). `None` while running, when the command never
    /// started, when it died by a signal (see `command_signal`), or when the
    /// substrate cannot report it.
    #[serde(default)]
    pub command_exit_code: Option<i32>,
    /// The signal that terminated the job command, when it died by one.
    #[serde(default)]
    pub command_signal: Option<i32>,
    pub error: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub command: Vec<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub tombstone_expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub ttl_seconds: u64,
    pub idle_timeout_seconds: Option<u64>,
    pub cleanup_token: String,
    pub host: SandboxHostInfo,
    #[serde(default)]
    pub addresses: Vec<String>,
    pub links: SandboxJobLinks,
    /// The starting point the workspace was branched from, when the launch
    /// named one.
    #[serde(default)]
    pub starting_point: Option<ResolvedStartingPoint>,
}

/// `GET /api/v1/sandbox-jobs` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxJobList {
    pub items: Vec<SandboxJob>,
}

/// `POST /api/v1/sandbox-jobs/cleanup` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxCleanupRequest {
    pub cleanup_token: String,
}

/// Outcome of a cleanup-token redemption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SandboxCleanupOutcome {
    Freed,
    AlreadyFreed,
}

/// `POST /api/v1/sandbox-jobs/cleanup` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxCleanupResponse {
    pub outcome: SandboxCleanupOutcome,
}

/// One substrate entry of the capability manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubstrateCapability {
    pub name: SandboxSubstrate,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isolation: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_jobs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// TTL limits advertised in the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityLimits {
    pub max_ttl_seconds: u64,
    pub default_ttl_seconds: u64,
}

/// The signed capability statement (spec § Capability manifest).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityManifest {
    pub schema: String,
    pub server_id: String,
    pub issued_at: chrono::DateTime<chrono::Utc>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub os: String,
    pub arch: String,
    pub substrates: Vec<SubstrateCapability>,
    pub limits: CapabilityLimits,
    pub labels: Vec<String>,
    /// Whether launches may name a `startingPoint`.
    #[serde(default)]
    pub starting_points: StartingPointCapability,
}

/// GitHub's runner-architecture spelling for a Rust `target_arch`.
pub fn github_arch_label(arch: &str) -> String {
    match arch {
        "x86_64" => "x64".into(),
        "aarch64" => "arm64".into(),
        "x86" => "x86".into(),
        "arm" => "arm".into(),
        other => other.into(),
    }
}

/// Derive the runner labels from a manifest's signed content (spec § Signing
/// rules). Deterministic and order-stable; duplicates removed.
pub fn derive_capability_labels(
    os: &str,
    arch: &str,
    substrates: &[SubstrateCapability],
    extra: &[String],
) -> Vec<String> {
    let mut labels = vec!["ah-sandbox".to_string()];
    for sub in substrates.iter().filter(|s| s.available) {
        labels.push(format!("ah-substrate-{}", sub.name));
    }
    labels.push(os.to_string());
    labels.push(github_arch_label(arch));
    labels.extend(extra.iter().cloned());
    let mut seen = std::collections::HashSet::new();
    labels.retain(|l| seen.insert(l.clone()));
    labels
}

/// `GET /api/v1/sandbox/capabilities` response: the manifest bytes plus an
/// Ed25519 signature over exactly those bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedCapabilityManifest {
    /// base64url (no padding) of the exact manifest JSON bytes that were signed.
    pub payload: String,
    /// base64url (no padding) Ed25519 signature over the decoded payload.
    pub signature: String,
    /// Always `Ed25519`.
    pub alg: String,
    /// `ahcap-` + first 16 hex chars of SHA-256(publicKey).
    pub key_id: String,
    /// base64url (no padding) 32-byte public key. Informational: verifiers pin
    /// the key out of band.
    pub public_key: String,
    /// Decoded copy of `payload`; informational only — never verify this.
    pub manifest: CapabilityManifest,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_request() -> CreateSandboxJobRequest {
        CreateSandboxJobRequest {
            name: "garm-runner-1".into(),
            substrate: SandboxSubstrate::LocalSandbox,
            command: vec!["true".into()],
            ..Default::default()
        }
    }

    #[test]
    fn substrate_round_trips_through_wire_spelling() {
        for sub in SandboxSubstrate::ALL {
            let json = serde_json::to_string(&sub).unwrap();
            assert_eq!(json, format!("\"{}\"", sub.as_str()));
            assert_eq!(sub.as_str().parse::<SandboxSubstrate>().unwrap(), sub);
        }
        assert!("container".parse::<SandboxSubstrate>().is_err());
    }

    #[test]
    fn request_validation_rejects_each_malformed_field() {
        assert!(valid_request().validate().is_ok());
        type Mutation = Box<dyn Fn(&mut CreateSandboxJobRequest)>;
        let cases: Vec<(&str, Mutation)> = vec![
            ("name", Box::new(|r| r.name = String::new())),
            ("name", Box::new(|r| r.name = "sbj_looks_like_an_id".into())),
            ("name", Box::new(|r| r.name = "has space".into())),
            ("command", Box::new(|r| r.command.clear())),
            ("command", Box::new(|r| r.command = vec!["a\0b".into()])),
            (
                "stdin",
                Box::new(|r| r.stdin = Some("x".repeat(MAX_STDIN_BYTES + 1))),
            ),
            (
                "env.1BAD",
                Box::new(|r| {
                    r.env.insert("1BAD".into(), "v".into());
                }),
            ),
            (
                "labels.Upper",
                Box::new(|r| {
                    r.labels.insert("Upper".into(), "v".into());
                }),
            ),
            (
                "workingDirectory",
                Box::new(|r| r.working_directory = Some("rel/path".into())),
            ),
            ("ttlSeconds", Box::new(|r| r.ttl_seconds = Some(0))),
            (
                "idleTimeoutSeconds",
                Box::new(|r| r.idle_timeout_seconds = Some(0)),
            ),
        ];
        for (field, mutate) in cases {
            let mut r = valid_request();
            mutate(&mut r);
            let err = r.validate().expect_err(field);
            assert_eq!(err.0, field);
        }
    }

    #[test]
    fn starting_point_both_forms_round_trip_through_the_wire() {
        let by_id: CreateSandboxJobRequest = serde_json::from_value(serde_json::json!({
            "name": "j1",
            "substrate": "local-sandbox",
            "command": ["true"],
            "startingPoint": { "snapshotId": "snap-abc123" }
        }))
        .unwrap();
        let sp = by_id.starting_point.clone().unwrap();
        assert_eq!(sp, StartingPointRequest::snapshot("snap-abc123"));
        assert_eq!(
            sp.selector(),
            Some(StartingPointSelector::Snapshot {
                snapshot_id: "snap-abc123"
            })
        );
        assert!(by_id.validate().is_ok());

        let by_ref: CreateSandboxJobRequest = serde_json::from_value(serde_json::json!({
            "name": "j2",
            "substrate": "local-sandbox",
            "command": ["true"],
            "startingPoint": {
                "repo": "https://example.com/org/repo",
                "ref": "refs/heads/main",
                "kind": "clean-build",
                "maxAgeSeconds": 604800
            }
        }))
        .unwrap();
        let sp = by_ref.starting_point.clone().unwrap();
        assert_eq!(sp.git_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(sp.max_age_seconds, Some(604800));
        assert_eq!(
            sp.selector(),
            Some(StartingPointSelector::Ref {
                repo: "https://example.com/org/repo",
                git_ref: "refs/heads/main",
                kind: SandboxStartingPointKind::CleanBuild,
            })
        );
        // Serialize → parse is the identity, with the wire spellings.
        let wire = serde_json::to_value(&by_ref).unwrap();
        assert_eq!(wire["startingPoint"]["ref"], "refs/heads/main");
        assert_eq!(wire["startingPoint"]["kind"], "clean-build");
        assert_eq!(
            serde_json::from_value::<CreateSandboxJobRequest>(wire).unwrap(),
            by_ref
        );
        // Absent stays absent.
        let plain = serde_json::to_value(valid_request()).unwrap();
        assert!(plain.get("startingPoint").is_none());
    }

    #[test]
    fn starting_point_validation_rejects_mixed_incomplete_and_unknown_forms() {
        let cases: Vec<(&str, StartingPointRequest)> = vec![
            (
                "startingPoint",
                StartingPointRequest {
                    snapshot_id: Some("s".into()),
                    repo: Some("r".into()),
                    ..Default::default()
                },
            ),
            (
                "startingPoint",
                StartingPointRequest {
                    snapshot_id: Some("s".into()),
                    kind: Some(SandboxStartingPointKind::CleanBuild),
                    ..Default::default()
                },
            ),
            ("startingPoint.repo", StartingPointRequest::default()),
            (
                "startingPoint.ref",
                StartingPointRequest {
                    repo: Some("r".into()),
                    kind: Some(SandboxStartingPointKind::CleanClone),
                    ..Default::default()
                },
            ),
            (
                "startingPoint.kind",
                StartingPointRequest {
                    repo: Some("r".into()),
                    git_ref: Some("main".into()),
                    ..Default::default()
                },
            ),
            (
                "startingPoint.kind",
                StartingPointRequest::for_ref("r", "main", SandboxStartingPointKind::Dirty),
            ),
            (
                "startingPoint.snapshotId",
                StartingPointRequest::snapshot(""),
            ),
            (
                "startingPoint.maxAgeSeconds",
                StartingPointRequest {
                    max_age_seconds: Some(0),
                    ..StartingPointRequest::snapshot("s")
                },
            ),
        ];
        for (field, sp) in cases {
            assert_eq!(sp.selector(), None, "{sp:?}");
            let mut r = valid_request();
            r.starting_point = Some(sp.clone());
            assert_eq!(r.validate().expect_err(field).0, field, "{sp:?}");
        }
        // Unknown kinds and members are malformed bodies.
        for bad in [
            serde_json::json!({ "repo": "r", "ref": "m", "kind": "warm" }),
            serde_json::json!({ "snapshotId": "s", "branch": "x" }),
        ] {
            assert!(serde_json::from_value::<StartingPointRequest>(bad).is_err());
        }
        assert!(StartingPointRequest::snapshot("s").key().contains("snapshotId=s"));
        assert_eq!(
            StartingPointRequest {
                max_age_seconds: Some(60),
                ..StartingPointRequest::for_ref("r", "main", SandboxStartingPointKind::CleanBuild)
            }
            .key(),
            "repo=r ref=main kind=clean-build maxAgeSeconds=60"
        );
    }

    #[test]
    fn starting_point_is_mutually_exclusive_with_working_directory() {
        let mut r = valid_request();
        r.starting_point = Some(StartingPointRequest::snapshot("s"));
        assert!(r.validate().is_ok());
        assert!(r.validate_option_combinations().is_ok());
        r.working_directory = Some("/work".into());
        assert!(r.validate().is_ok(), "structurally fine");
        assert_eq!(
            r.validate_option_combinations().unwrap_err().0,
            "startingPoint"
        );
    }

    #[test]
    fn job_and_manifest_parse_records_written_before_starting_points() {
        // A ledger record / manifest serialized before AH5 has no
        // startingPoint(s) member; it must still parse.
        let mut job = serde_json::json!({
            "id": "sbj_0", "name": "n", "substrate": "local-sandbox", "state": "running",
            "terminationReason": null, "exitCode": null, "error": null, "labels": {},
            "command": ["true"], "createdAt": "2026-09-24T12:00:00Z", "startedAt": null,
            "endedAt": null, "expiresAt": "2026-09-24T18:00:00Z", "tombstoneExpiresAt": null,
            "ttlSeconds": 21600, "idleTimeoutSeconds": null, "cleanupToken": "t",
            "host": { "serverId": "s", "os": "linux", "arch": "x86_64" },
            "links": { "self": "/a", "logs": "/b" }
        });
        let parsed: SandboxJob = serde_json::from_value(job.clone()).unwrap();
        assert_eq!(parsed.starting_point, None);
        job["startingPoint"] = serde_json::json!({
            "snapshotId": "sp-1", "repo": "r", "ref": null, "kind": "dirty",
            "sourceCommit": "abc", "createdAt": "2026-09-24T11:00:00Z"
        });
        let parsed: SandboxJob = serde_json::from_value(job).unwrap();
        let sp = parsed.starting_point.unwrap();
        assert_eq!(sp.kind, SandboxStartingPointKind::Dirty);
        assert_eq!(sp.git_ref, None);

        let manifest: CapabilityManifest = serde_json::from_value(serde_json::json!({
            "schema": CAPABILITY_MANIFEST_SCHEMA, "serverId": "s",
            "issuedAt": "2026-09-24T12:00:00Z", "expiresAt": "2026-09-24T12:10:00Z",
            "os": "linux", "arch": "x86_64", "substrates": [],
            "limits": { "maxTtlSeconds": 1, "defaultTtlSeconds": 1 }, "labels": []
        }))
        .unwrap();
        assert_eq!(manifest.starting_points, StartingPointCapability::default());
        assert!(!manifest.starting_points.supported);
    }

    #[test]
    fn options_reject_dynamic_mode_and_flag_injection() {
        let dynamic = SandboxJobOptions {
            mode: Some("dynamic".into()),
            ..Default::default()
        };
        assert_eq!(dynamic.validate().unwrap_err().0, "sandbox.mode");
        let injected = SandboxJobOptions {
            memory_max: Some("--allow-network=yes".into()),
            ..Default::default()
        };
        assert_eq!(injected.validate().unwrap_err().0, "sandbox.memoryMax");
    }

    #[test]
    fn options_always_force_static_mode_and_no_escape() {
        let args = SandboxJobOptions {
            allow_network: Some(true),
            pids_max: Some(128),
            ..Default::default()
        }
        .to_cli_args();
        assert_eq!(
            args,
            vec![
                "--mode",
                "static",
                "--no-escape",
                "--allow-network",
                "yes",
                "--pids-max",
                "128"
            ]
        );
    }

    /// `allowNestedSandbox` reaches the launcher as its flag, both ways,
    /// and an omitted value passes nothing (the launcher's default is no).
    #[test]
    fn allow_nested_sandbox_maps_to_its_flag() {
        let parsed: SandboxJobOptions =
            serde_json::from_value(serde_json::json!({ "allowNestedSandbox": true })).unwrap();
        assert_eq!(parsed.allow_nested_sandbox, Some(true));
        let args = parsed.to_cli_args();
        assert_eq!(
            args[3..],
            ["--allow-nested-sandbox".to_string(), "yes".to_string()]
        );
        let off = SandboxJobOptions {
            allow_nested_sandbox: Some(false),
            ..Default::default()
        };
        assert!(
            off.to_cli_args()
                .ends_with(&["--allow-nested-sandbox".to_string(), "no".to_string()])
        );
        assert!(
            !SandboxJobOptions::default()
                .to_cli_args()
                .iter()
                .any(|arg| arg == "--allow-nested-sandbox")
        );
    }

    #[test]
    fn labels_advertise_only_available_substrates() {
        let subs = vec![
            SubstrateCapability {
                name: SandboxSubstrate::LocalSandbox,
                available: true,
                isolation: vec![],
                max_concurrent_jobs: None,
                reason: None,
            },
            SubstrateCapability {
                name: SandboxSubstrate::Vm,
                available: false,
                isolation: vec![],
                max_concurrent_jobs: None,
                reason: Some("n/a".into()),
            },
        ];
        let labels =
            derive_capability_labels("linux", "x86_64", &subs, &["linux".into(), "gpu".into()]);
        assert_eq!(
            labels,
            vec![
                "ah-sandbox",
                "ah-substrate-local-sandbox",
                "linux",
                "x64",
                "gpu"
            ]
        );
    }

    #[test]
    fn garm_status_mapping_matches_spec_table() {
        assert_eq!(
            SandboxJobState::Pending.garm_status(),
            Some("pending_create")
        );
        assert_eq!(SandboxJobState::Running.garm_status(), Some("running"));
        assert_eq!(SandboxJobState::Exited.garm_status(), Some("stopped"));
        assert_eq!(SandboxJobState::Destroyed.garm_status(), None);
    }
}

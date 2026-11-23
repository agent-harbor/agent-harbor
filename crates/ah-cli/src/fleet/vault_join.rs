// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Declared vault-device enrollment: Self-Hosted-Fleet.md §3.2.2.
//!
//! A host configured once, at its first installation, declares in its managed
//! configuration that it joins the vault the operator's other machines share:
//!
//! ```toml
//! [servers.hub]
//! url = "https://hub.example"
//! auth_mode = "api_key"
//! api_key_file = "/run/secrets/agent-harbor-hub.key"
//! enroll = true
//! join_vault = true
//! vault_fingerprint = "ABCD:EF01:2345:6789"   # optional pin
//! device_name = "builder"                     # optional
//! ```
//!
//! The per-user daemon (the one service of §3.2.1, no unit of its own) then
//! performs `ah credentials device enroll` for it, without prompts and without
//! waiting: every pass posts the request (or resumes the one it saved, §3.6.1),
//! asks the relay once, and returns. The fingerprint to approve is recorded in
//! `vault/join-status.json`, which `ah login status` shows, and in the daemon
//! log. The approval on a trusted device (`ah credentials device approve <FP>`)
//! stays a human act. The pass after the approval joins, moving aside any
//! vault the host held that is not this device's own (a deployed copy of
//! `umk.json`, possibly a symlink, or a vault whose `umk.json` is a dangling
//! symlink: its key is gone, and its roster pins the join when it can), and
//! pulls. A host that is already a device of the vault does nothing at all.
//!
//! The join itself is [`crate::credentials::device_enrollment`]'s: this module
//! is the schedule, the declaration and the status record around
//! [`begin_join`], [`poll_grant`] and [`finish_join`], the same functions
//! `ah credentials device enroll` runs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_vault::{Fingerprint, Vault};
use ah_vault_sync_client::{VaultSyncClient, VaultSyncTransport};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use super::declared::DeclarationError;
use crate::credentials::device_enrollment::{
    GrantPoll, HostVault, JoinOptions, JoinReport, RequestOrigin, begin_join, check_vault_pin,
    classify_host_vault, device_name_or_default, drop_gone_request, finish_join, poll_grant,
};
use crate::login::session::SessionStore;

/// The catalog key that declares the join (`[servers.<name>] join_vault = true`).
pub const JOIN_VAULT_KEY: &str = "join_vault";
/// The optional pin: the vault fingerprint the grant must carry.
pub const VAULT_FINGERPRINT_KEY: &str = "vault_fingerprint";
/// The optional name this device posts its request with.
pub const DEVICE_NAME_KEY: &str = "device_name";
/// The status record `ah login status` reads (`vault/join-status.json`).
pub const STATUS_FILE: &str = "join-status.json";

/// How often a pass runs while a request waits for its approval: the relay is
/// asked once per pass, so an approval is noticed within this (plus the
/// daemon's 15 s retry tick), not after the failure backoff.
pub const PENDING_POLL: Duration = Duration::from_secs(30);
/// The first retry delay after a failed pass; it doubles up to [`RETRY_MAX`].
const RETRY_BASE: Duration = Duration::from_secs(30);
/// The longest retry delay after failed passes.
const RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// How long the relay keeps a request (`ah-rest-server`'s enrollment relay).
const RELAY_REQUEST_LIFETIME_MS: i64 = 60 * 60 * 1000;
/// The longest `device_name` a declaration may set.
const MAX_DEVICE_NAME_CHARS: usize = 64;
/// Bound on one pass's network work, for the same reason as the exchange's:
/// the pass runs on tasks the daemon's shutdown waits on.
const PASS_TIMEOUT: Duration = Duration::from_secs(120);

/// One valid declaration: an enabled catalog entry with `join_vault = true`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredVaultJoin {
    /// The `[servers.<name>]` name, for messages.
    pub catalog_name: String,
    /// The entry's `url`: the server whose relay carries the request.
    pub url: String,
    /// The `vault_fingerprint` pin, as written.
    pub vault_fingerprint: Option<String>,
    /// The `device_name`, trimmed.
    pub device_name: Option<String>,
    /// The entry's `api_key_file` when it signs in with an API key
    /// (`auth_mode = "api_key"`); otherwise the join uses the session stored
    /// for `url` (`ah login`, or the declared enrollment's exchange).
    pub api_key_file: Option<PathBuf>,
}

/// Parse the `join_vault` declarations of a `[servers]` table.
///
/// At most one server may declare it: a host joins one vault. Several are each
/// an error and none is honoured, since choosing one would be a guess.
pub(crate) fn parse_declarations(
    servers: &BTreeMap<&String, &serde_json::Value>,
) -> (Option<DeclaredVaultJoin>, Vec<DeclarationError>) {
    let mut joins = Vec::new();
    let mut errors = Vec::new();
    for (name, value) in servers {
        match parse_declaration(name, value) {
            Ok(Some(join)) => joins.push(join),
            Ok(None) => {}
            Err(error) => errors.push(error),
        }
    }
    if joins.len() > 1 {
        let names: Vec<&str> = joins.iter().map(|join| join.catalog_name.as_str()).collect();
        for join in &joins {
            errors.push(DeclarationError {
                catalog_name: join.catalog_name.clone(),
                url: Some(join.url.clone()),
                message: format!(
                    "server '{}': `{JOIN_VAULT_KEY} = true` is set for several servers ({}); a \
                     host joins one vault, so none is honoured (Self-Hosted-Fleet.md §3.2.2)",
                    join.catalog_name,
                    names.join(", ")
                ),
            });
        }
        return (None, errors);
    }
    (joins.pop(), errors)
}

/// Parse one catalog entry. `Ok(None)` when it does not declare a join. The
/// errors name keys and never quote a value.
fn parse_declaration(
    name: &str,
    value: &serde_json::Value,
) -> Result<Option<DeclaredVaultJoin>, DeclarationError> {
    let url = value
        .get("url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
        .map(str::to_string);
    let fail = |message: String| DeclarationError {
        catalog_name: name.to_string(),
        url: url.clone(),
        message: format!("server '{name}': {message} (Self-Hosted-Fleet.md §3.2.2)"),
    };
    let disabled = value.get("enabled") == Some(&serde_json::Value::Bool(false));
    let declared = match value.get(JOIN_VAULT_KEY) {
        None | Some(serde_json::Value::Bool(false)) => false,
        Some(serde_json::Value::Bool(true)) => true,
        Some(_) => return Err(fail(format!("`{JOIN_VAULT_KEY}` must be a boolean"))),
    };
    if disabled {
        return Ok(None);
    }
    if !declared {
        for key in [VAULT_FINGERPRINT_KEY, DEVICE_NAME_KEY] {
            if value.get(key).is_some() {
                return Err(fail(format!(
                    "`{key}` is set without `{JOIN_VAULT_KEY} = true`"
                )));
            }
        }
        return Ok(None);
    }
    // Fixed text, never serde's: its messages quote the offending value.
    let entry: ServerEntry = serde_json::from_value(value.clone())
        .map_err(|_| fail("the catalog entry does not parse".to_string()))?;
    // The join's own refusals first, so they name what a join needs; then the
    // entry's general validation (its messages name keys, never values).
    let api_key_file = if entry.auth_mode == ServerAuthMode::ApiKey {
        if entry.api_key.is_some() {
            return Err(fail(format!(
                "`{JOIN_VAULT_KEY} = true` does not accept an inline `api_key`; put the key in a \
                 file and name it with `api_key_file`"
            )));
        }
        let Some(file) = entry.api_key_file.clone().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(fail(format!(
                "`{JOIN_VAULT_KEY} = true` with `auth_mode = \"api_key\"` requires \
                 `api_key_file`"
            )));
        };
        Some(file)
    } else {
        None
    };
    entry.validate().map_err(fail)?;
    let vault_fingerprint = match value.get(VAULT_FINGERPRINT_KEY) {
        None => None,
        Some(serde_json::Value::String(pin)) if check_vault_pin(pin).is_ok() => {
            Some(pin.trim().to_string())
        }
        Some(_) => {
            return Err(fail(format!(
                "`{VAULT_FINGERPRINT_KEY}` must be a vault fingerprint of at least 16 hex \
                 digits, as `ah credentials device list` shows it on a trusted device"
            )));
        }
    };
    let device_name = match value.get(DEVICE_NAME_KEY) {
        None => None,
        Some(serde_json::Value::String(device))
            if !device.trim().is_empty()
                && device.trim().chars().count() <= MAX_DEVICE_NAME_CHARS
                && !device.chars().any(char::is_control) =>
        {
            Some(device.trim().to_string())
        }
        Some(_) => {
            return Err(fail(format!(
                "`{DEVICE_NAME_KEY}` must be a non-empty name of at most \
                 {MAX_DEVICE_NAME_CHARS} characters without control characters"
            )));
        }
    };
    Ok(Some(DeclaredVaultJoin {
        catalog_name: name.to_string(),
        url: entry.url.trim().to_string(),
        vault_fingerprint,
        device_name,
        api_key_file,
    }))
}

// =============================================================================
// The status record
// =============================================================================

/// What the last pass found, as `ah login status` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultJoinState {
    /// A request waits for an approval on a trusted device.
    Pending,
    /// This host is a device of the vault.
    Joined,
    /// The last pass failed; `last_error` says why.
    Error,
}

/// The request waiting for approval: public facts only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRequestStatus {
    /// The joining device's id (the relay entry id).
    pub device_id: String,
    /// The name it was posted with.
    pub device_name: String,
    /// The fingerprint to approve (`XXXX:XXXX:XXXX:XXXX`).
    pub fingerprint: String,
    /// The same fingerprint as a word phrase.
    pub fingerprint_phrase: String,
    /// When this host posted it (Unix milliseconds).
    pub posted_at_ms: i64,
    /// When the relay drops it, by this host's clock (posted plus one hour).
    pub expires_at_ms: i64,
}

/// `vault/join-status.json`: written by the daemon's declared join after
/// every pass that did something, read by `ah login status` without the
/// daemon. Never holds a secret: no passphrase, key, token or grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultJoinStatus {
    /// The server whose relay carries the request.
    pub server: String,
    /// Its `[servers.<name>]` name.
    pub catalog_name: String,
    /// What the last pass found.
    pub state: VaultJoinState,
    /// When the last pass ran (Unix milliseconds).
    pub updated_at_ms: i64,
    /// The request waiting for approval, while there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<PendingRequestStatus>,
    /// The vault fingerprint the join is pinned to (declared, or the vault the
    /// host held).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_vault_fingerprint: Option<String>,
    /// Once joined: this device's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// Once joined: the vault's fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_fingerprint: Option<String>,
    /// Where the vault the host held was moved aside to, when it held one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_aside: Option<PathBuf>,
    /// Once joined: whether the first pull completed. A failed pull is
    /// retried by the next pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulled: Option<bool>,
    /// While the vault this host holds has lost its key: the path of its
    /// `umk.json`, a symlink whose target is missing (the join moves the link
    /// aside and never follows it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_key_dangling: Option<PathBuf>,
    /// The number of invited devices of that vault's roster the grant's vault
    /// must have signed: how a held vault whose key is gone pins the join.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_to_held_roster: Option<usize>,
    /// Whether the waiting request, or the completed join, is pinned to no
    /// vault at all: whichever vault the relay answers with is accepted, so
    /// the operator compares the vault fingerprint with a trusted device's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unpinned: bool,
    /// Why the last pass failed (no secret, names files and keys only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl VaultJoinStatus {
    /// The command to run on a trusted device, while a request waits.
    pub fn approve_command(&self) -> Option<String> {
        self.request
            .as_ref()
            .map(|request| format!("ah credentials device approve {}", request.fingerprint))
    }

    /// The JSON `ah login status --json` carries (`vault_join`).
    pub fn to_json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        if let (Some(command), Some(object)) = (self.approve_command(), value.as_object_mut()) {
            object.insert("approve_command".to_string(), command.into());
        }
        value
    }

    /// The line `ah login status` prints.
    pub fn status_line(&self) -> String {
        let head = format!("vault join ({}, {})", self.catalog_name, self.server);
        let mut line = match self.state {
            VaultJoinState::Joined => format!(
                "{head}: joined the vault {} as device {}",
                self.vault_fingerprint.as_deref().unwrap_or("?"),
                self.device_id.as_deref().unwrap_or("?")
            ),
            VaultJoinState::Pending => format!("{head}: waiting for approval"),
            VaultJoinState::Error => format!(
                "{head}: error: {}",
                self.last_error.as_deref().unwrap_or("unknown")
            ),
        };
        if let Some(request) = &self.request {
            line.push_str(&format!(
                "; fingerprint {} ({}), posted {}, the server drops it about {}; on a trusted \
                 device run `ah credentials device approve {}`",
                request.fingerprint,
                request.fingerprint_phrase,
                rfc3339(request.posted_at_ms),
                rfc3339(request.expires_at_ms),
                request.fingerprint
            ));
        }
        if let Some(link) = &self.held_key_dangling {
            line.push_str(&format!(
                "; the key file {} of the vault this host holds is a dangling symlink (its target \
                 is missing): the join moves the link aside and never follows it",
                link.display()
            ));
        }
        if self.state != VaultJoinState::Joined {
            if let Some(pin) = &self.pinned_vault_fingerprint {
                line.push_str(&format!("; pinned to the vault {}", short_pin(pin)));
            }
            if let Some(devices) = self.pinned_to_held_roster {
                line.push_str(&format!(
                    "; pinned to the vault that signed the {devices} invited device(s) of the \
                     roster this host holds"
                ));
            }
            if self.unpinned {
                line.push_str(
                    "; NOT pinned to a vault: after the join compare its vault fingerprint with \
                     `ah credentials device list` on a trusted device, or declare \
                     `vault_fingerprint`",
                );
            }
        } else if self.unpinned {
            line.push_str(&format!(
                "; joined without a vault pin: compare the vault fingerprint {} with `ah \
                 credentials device list` on a trusted device",
                self.vault_fingerprint.as_deref().unwrap_or("?")
            ));
        }
        if let Some(moved) = &self.moved_aside {
            line.push_str(&format!(
                "; the vault this host held was moved aside to {}",
                moved.display()
            ));
        }
        if self.state == VaultJoinState::Joined && self.pulled == Some(false) {
            line.push_str(&format!(
                "; the first pull failed and is retried: {}",
                self.last_error.as_deref().unwrap_or("unknown")
            ));
        }
        line
    }
}

/// A pin as shown: its first 16 hex digits in the short form.
fn short_pin(pin: &str) -> String {
    let digits: String = pin.chars().filter(char::is_ascii_hexdigit).take(16).collect();
    digits
        .as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).to_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

fn rfc3339(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| ms.to_string())
}

/// Where the status record lives.
pub fn status_path(credentials_dir: &Path) -> PathBuf {
    credentials_dir.join("vault").join(STATUS_FILE)
}

/// The status record, if a declared join ever ran on this host. An
/// unreadable record reads as none (it is a report, not state).
pub fn read_status(credentials_dir: &Path) -> Option<VaultJoinStatus> {
    let bytes = std::fs::read(status_path(credentials_dir)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Write the status record: owner-only, atomically, never through a link.
fn write_status(credentials_dir: &Path, status: &VaultJoinStatus) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use std::io::Write as _;
    let path = status_path(credentials_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(status).context("encode the join status")?;
    {
        let mut file = crate::login::session::create_private_file(&tmp)?;
        file.write_all(&json).with_context(|| format!("write {}", tmp.display()))?;
    }
    std::fs::rename(&tmp, &path).with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

// =============================================================================
// The pass and its schedule
// =============================================================================

/// What one pass did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultJoinOutcome {
    /// The host was already a device of its vault: nothing was done.
    AlreadyJoined,
    /// This pass joined (and pulled, unless `pull_error`).
    Joined {
        /// This device's id.
        device_id: String,
        /// The joined vault's fingerprint.
        vault_fingerprint: String,
        /// Where the vault the host held was moved aside to.
        moved_aside: Option<PathBuf>,
        /// Why the first pull failed, when it did.
        pull_error: Option<String>,
    },
    /// A request waits for its approval.
    Pending {
        /// The fingerprint to approve.
        fingerprint: String,
        /// The same fingerprint as a word phrase.
        phrase: String,
        /// Whether this pass posted it (rather than resumed it).
        posted: bool,
        /// Whether it replaces one the relay dropped.
        replaced_expired: bool,
        /// Whether a grant is checked against a vault pin (declared, saved,
        /// the held vault, or a keyless held vault's roster).
        pinned: bool,
        /// Whether the vault this host holds has lost its key (`umk.json` is
        /// a dangling symlink).
        held_key_missing: bool,
    },
    /// The pass failed; the reason is recorded and logged.
    Failed(String),
    /// Not run: the schedule said it was not due, or the host is settled.
    NotDue,
}

/// What the daemon remembers between passes. Shared by every clone of the
/// daemon's [`super::declared::DeclaredEnrollments`].
#[derive(Default)]
pub(crate) struct Runner {
    /// Serializes passes: the startup pass, the retry loop and the passes a
    /// poke starts must never post two requests.
    pass: tokio::sync::Mutex<()>,
    schedule: Mutex<Schedule>,
}

#[derive(Default)]
struct Schedule {
    /// Set once the host is a device of its vault and pulled: the membership
    /// files as they were then. While they are unchanged no pass runs at all.
    settled: Option<Vec<FileStamp>>,
    /// When the next scheduled pass is due (`None`: at once).
    next_due: Option<Instant>,
    /// The failure backoff.
    backoff: Option<Duration>,
    /// The request whose fingerprint was last logged at info level.
    announced: Option<String>,
}

/// A file's identity and version, enough to notice it was replaced.
type FileStamp = Option<(u64, Option<SystemTime>, bool, u64)>;

fn membership_stamp(credentials_dir: &Path) -> Vec<FileStamp> {
    ah_vault::VaultPaths::new(credentials_dir)
        .device_membership_files()
        .iter()
        .map(|path| {
            let meta = std::fs::symlink_metadata(path).ok()?;
            #[cfg(unix)]
            let inode = std::os::unix::fs::MetadataExt::ino(&meta);
            #[cfg(not(unix))]
            let inode = 0;
            Some((meta.len(), meta.modified().ok(), meta.is_symlink(), inode))
        })
        .collect()
}

impl Runner {
    /// Whether a scheduled pass is due now.
    pub(crate) fn due(&self, credentials_dir: &Path) -> bool {
        let schedule = self.schedule.lock().unwrap_or_else(|p| p.into_inner());
        if schedule
            .settled
            .as_ref()
            .is_some_and(|stamp| *stamp == membership_stamp(credentials_dir))
        {
            return false;
        }
        schedule.next_due.is_none_or(|due| Instant::now() >= due)
    }

    /// Whether the declared join has not reached a settled device yet.
    pub(crate) fn unsettled(&self) -> bool {
        self.schedule.lock().unwrap_or_else(|p| p.into_inner()).settled.is_none()
    }

    /// Run one pass for `join` (or record `errors`), unless it is not due.
    /// `force` runs it even before its scheduled time (a daemon start, an `ah`
    /// poke), but never on a settled host.
    pub(crate) async fn run(
        &self,
        join: Option<&DeclaredVaultJoin>,
        errors: &[DeclarationError],
        credentials_dir: &Path,
        passphrase: Result<String, String>,
        force: bool,
    ) -> VaultJoinOutcome {
        let _pass = self.pass.lock().await;
        {
            let schedule = self.schedule.lock().unwrap_or_else(|p| p.into_inner());
            let settled = schedule
                .settled
                .as_ref()
                .is_some_and(|stamp| *stamp == membership_stamp(credentials_dir));
            let scheduled = schedule.next_due.is_none_or(|due| Instant::now() >= due);
            if settled || (!force && !scheduled) {
                return VaultJoinOutcome::NotDue;
            }
        }
        let outcome = if let Some(error) = errors.first() {
            let message =
                errors.iter().map(|error| error.message.as_str()).collect::<Vec<_>>().join("; ");
            warn!(
                component = "ah-fleet-vault-join",
                error = %message,
                "a declared vault join is misconfigured"
            );
            record_failure(
                credentials_dir,
                &error.catalog_name,
                error.url.as_deref().unwrap_or(""),
                &message,
                None,
            );
            VaultJoinOutcome::Failed(message)
        } else if let Some(join) = join {
            // Boxed: the pass (post, poll, join, pull) is a large future, and
            // it runs on tokio worker threads with their default stack.
            match tokio::time::timeout(
                PASS_TIMEOUT,
                Box::pin(pass(join, credentials_dir, passphrase)),
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(_) => {
                    let message = format!(
                        "server '{}': the vault join pass timed out after {}s",
                        join.catalog_name,
                        PASS_TIMEOUT.as_secs()
                    );
                    record_failure(
                        credentials_dir,
                        &join.catalog_name,
                        &join.url,
                        &message,
                        None,
                    );
                    VaultJoinOutcome::Failed(message)
                }
            }
        } else {
            return VaultJoinOutcome::NotDue;
        };
        self.after(&outcome, credentials_dir);
        outcome
    }

    /// Update the schedule after a pass, and log what an operator must see.
    fn after(&self, outcome: &VaultJoinOutcome, credentials_dir: &Path) {
        let mut schedule = self.schedule.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        match outcome {
            VaultJoinOutcome::AlreadyJoined
            | VaultJoinOutcome::Joined {
                pull_error: None, ..
            } => {
                schedule.settled = Some(membership_stamp(credentials_dir));
                schedule.next_due = None;
                schedule.backoff = None;
                schedule.announced = None;
            }
            VaultJoinOutcome::Pending {
                fingerprint,
                phrase,
                replaced_expired,
                pinned,
                held_key_missing,
                ..
            } => {
                schedule.settled = None;
                schedule.next_due = Some(now + PENDING_POLL);
                schedule.backoff = None;
                // Once per request and daemon: at the first pass that sees it
                // (posted now, or resumed after a restart), and again for the
                // request that replaces an expired one.
                if schedule.announced.as_deref() != Some(fingerprint.as_str()) {
                    schedule.announced = Some(fingerprint.clone());
                    info!(
                        component = "ah-fleet-vault-join",
                        fingerprint = %fingerprint,
                        phrase = %phrase,
                        replaced_expired = *replaced_expired,
                        "this host asks to join the vault: on a trusted, unlocked device run \
                         `ah credentials device approve {fingerprint}` (it checks again every {}s)",
                        PENDING_POLL.as_secs()
                    );
                    if *held_key_missing {
                        warn!(
                            component = "ah-fleet-vault-join",
                            key_file = %ah_vault::VaultPaths::new(credentials_dir)
                                .umk_file()
                                .display(),
                            "the key file of the vault this host holds is a dangling symlink \
                             (its target is missing); the join will move the link and the \
                             vault's membership files aside, never following the link"
                        );
                    }
                    if !*pinned {
                        warn!(
                            component = "ah-fleet-vault-join",
                            fingerprint = %fingerprint,
                            "the vault enrollment request is NOT pinned to a vault: whichever \
                             vault approves it is joined; compare the vault fingerprint after the \
                             join with `ah credentials device list` on a trusted device, or \
                             declare `vault_fingerprint`"
                        );
                    }
                } else {
                    debug!(
                        component = "ah-fleet-vault-join",
                        fingerprint = %fingerprint,
                        "the vault enrollment request is still waiting for approval"
                    );
                }
            }
            VaultJoinOutcome::Joined { .. } | VaultJoinOutcome::Failed(_) => {
                let delay = schedule.backoff.unwrap_or(RETRY_BASE);
                schedule.settled = None;
                schedule.next_due = Some(now + delay);
                schedule.backoff = Some(delay.saturating_mul(2).min(RETRY_MAX));
            }
            VaultJoinOutcome::NotDue => {}
        }
    }

    #[cfg(test)]
    fn next_delay(&self) -> Option<Duration> {
        let schedule = self.schedule.lock().unwrap_or_else(|p| p.into_inner());
        schedule.next_due.map(|due| due.saturating_duration_since(Instant::now()))
    }
}

/// Record a failed pass: the status record keeps the request that is still
/// waiting, if any, so its fingerprint stays visible.
fn record_failure(
    credentials_dir: &Path,
    catalog_name: &str,
    server: &str,
    message: &str,
    pin: Option<String>,
) {
    let vault = Vault::open(credentials_dir);
    let saved = vault.pending_enrollment().ok().flatten();
    let request = saved.as_ref().map(|saved| request_status(&saved.request, saved.posted_at_ms));
    let pin =
        pin.or_else(|| saved.as_ref().and_then(|saved| saved.expect_vault_fingerprint.clone()));
    let roster_pin = saved
        .as_ref()
        .map(|saved| saved.expect_vault_signed_devices.len())
        .filter(|devices| *devices > 0);
    // Only a waiting request is said to be unpinned: without one there is
    // nothing a pin would apply to yet.
    let unpinned = request.is_some() && pin.is_none() && roster_pin.is_none();
    save_status(
        credentials_dir,
        VaultJoinStatus {
            server: server.to_string(),
            catalog_name: catalog_name.to_string(),
            state: VaultJoinState::Error,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            request,
            pinned_vault_fingerprint: pin,
            device_id: None,
            vault_fingerprint: None,
            moved_aside: None,
            pulled: None,
            last_error: Some(message.to_string()),
            held_key_dangling: dangling_key(&vault),
            pinned_to_held_roster: roster_pin,
            unpinned,
        },
    );
}

/// The path of the held vault's `umk.json` when it is a dangling symlink.
fn dangling_key(vault: &Vault) -> Option<PathBuf> {
    vault.umk_is_dangling_symlink().then(|| vault.paths().umk_file())
}

fn save_status(credentials_dir: &Path, status: VaultJoinStatus) {
    if let Err(error) = write_status(credentials_dir, &status) {
        warn!(
            component = "ah-fleet-vault-join",
            error = %format!("{error:#}"),
            "could not write the vault join status record; `ah login status` will not show it"
        );
    }
}

fn request_status(
    request: &ah_vault::EnrollmentRequest,
    posted_at_ms: i64,
) -> PendingRequestStatus {
    let fingerprint: Fingerprint = request.computed_fingerprint();
    PendingRequestStatus {
        device_id: request.id.clone(),
        device_name: request.name.clone(),
        fingerprint: fingerprint.short,
        fingerprint_phrase: fingerprint.phrase,
        posted_at_ms,
        expires_at_ms: posted_at_ms.saturating_add(RELAY_REQUEST_LIFETIME_MS),
    }
}

/// The relay transport for `join`: the entry's API key when it signs in with
/// one (read on every attempt, like the declared enrollment's), else the
/// session stored for its URL, renewed first when its access token expired.
async fn transport_for(
    join: &DeclaredVaultJoin,
    credentials_dir: &Path,
) -> Result<VaultSyncTransport, String> {
    if let Some(file) = &join.api_key_file {
        let key = super::declared::read_api_key_file(&join.catalog_name, file)?;
        return VaultSyncTransport::from_url_api_key(&join.url, key)
            .map_err(|_| format!("server '{}': its `url` is not usable", join.catalog_name));
    }
    let store = SessionStore::load(&SessionStore::path_in(credentials_dir))
        .map_err(|err| format!("load the session store: {err:#}"))?;
    let Some(session) = store.find_for_url(&join.url).cloned() else {
        return Err(format!(
            "server '{}': `{JOIN_VAULT_KEY}` needs a session for {}: declare `enroll = true` \
             with an `api_key_file` for it, or run `ah login --server {}`",
            join.catalog_name, join.url, join.catalog_name
        ));
    };
    let token = if session.is_effectively_expired(chrono::Utc::now().timestamp()) {
        crate::login::renewal::StoredSessionRenewal::new(
            session.server.clone(),
            credentials_dir.to_path_buf(),
            join.catalog_name.clone(),
        )
        .renew_access_token(None)
        .await?
    } else {
        session.access_token.clone()
    };
    VaultSyncTransport::from_url(&session.server, token)
        .map_err(|_| format!("server '{}': its `url` is not usable", join.catalog_name))
}

/// One pass: see the [module documentation](self).
async fn pass(
    join: &DeclaredVaultJoin,
    credentials_dir: &Path,
    passphrase: Result<String, String>,
) -> VaultJoinOutcome {
    let failed = |message: String, pin: Option<String>| {
        let pin = pin.or_else(|| join.vault_fingerprint.clone());
        warn!(
            component = "ah-fleet-vault-join",
            server = %join.url,
            error = %message,
            "the declared vault join did not complete; recorded for `ah login status`, retried"
        );
        record_failure(
            credentials_dir,
            &join.catalog_name,
            &join.url,
            &message,
            pin,
        );
        VaultJoinOutcome::Failed(message)
    };
    let passphrase = match passphrase {
        Ok(passphrase) => passphrase,
        Err(reason) => {
            return failed(
                format!(
                    "server '{}': `{JOIN_VAULT_KEY}` needs the vault passphrase in the daemon's \
                     environment: {reason}",
                    join.catalog_name
                ),
                None,
            );
        }
    };
    let options = JoinOptions {
        server: join.url.clone(),
        device_name: device_name_or_default(join.device_name.as_deref()),
        passphrase,
        expect_vault_fingerprint: join.vault_fingerprint.clone(),
        wait: Duration::ZERO,
        poll_interval: Duration::ZERO,
        replace_unopenable_device_vault: true,
    };
    let mut vault = Vault::open(credentials_dir);
    let mut previous = read_status(credentials_dir);
    if previous.as_ref().is_some_and(|status| {
        !crate::credentials::device_enrollment::same_server(&status.server, &join.url)
    }) {
        previous = None;
    }
    match classify_host_vault(&vault, &options) {
        Ok(HostVault::OwnDevice) => {
            return Box::pin(already_joined(
                join,
                credentials_dir,
                &mut vault,
                &options,
                previous,
            ))
            .await;
        }
        Ok(_) => {}
        Err(error) => return failed(format!("server '{}': {error:#}", join.catalog_name), None),
    }
    let transport = match transport_for(join, credentials_dir).await {
        Ok(transport) => transport,
        Err(message) => return failed(message, None),
    };
    let mut prepared = match Box::pin(begin_join(&mut vault, &transport, &options)).await {
        Ok(prepared) => prepared,
        Err(error) => return failed(format!("server '{}': {error:#}", join.catalog_name), None),
    };
    let mut replaced_expired = false;
    let grant = loop {
        match poll_grant(&transport, &prepared.request).await {
            Ok(GrantPoll::Granted(grant)) => break *grant,
            Ok(GrantPoll::Pending) => {
                return pending(join, credentials_dir, &prepared, replaced_expired, &options);
            }
            Ok(GrantPoll::Gone)
                if prepared.origin == RequestOrigin::Resumed && !replaced_expired =>
            {
                // The relay dropped the request (it keeps one for an hour):
                // post a new one at once and show its fingerprint.
                let gone = drop_gone_request(&vault, &prepared.request);
                info!(
                    component = "ah-fleet-vault-join",
                    server = %join.url,
                    reason = %gone,
                    "the vault enrollment request expired on the server; posting a new one"
                );
                prepared = match Box::pin(begin_join(&mut vault, &transport, &options)).await {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        return failed(format!("server '{}': {error:#}", join.catalog_name), None);
                    }
                };
                replaced_expired = true;
            }
            Ok(GrantPoll::Gone) => {
                let gone = drop_gone_request(&vault, &prepared.request);
                return failed(format!("server '{}': {gone:#}", join.catalog_name), None);
            }
            Err(error) => {
                return failed(
                    format!("server '{}': {error:#}", join.catalog_name),
                    prepared.held.as_ref().map(|held| held.digest_hex.clone()),
                );
            }
        }
    };
    let report = match Box::pin(finish_join(
        &mut vault, &transport, prepared, grant, &options,
    ))
    .await
    {
        Ok(report) => report,
        Err(error) => return failed(format!("server '{}': {error:#}", join.catalog_name), None),
    };
    info!(
        component = "ah-fleet-vault-join",
        server = %join.url,
        device = %report.device_id,
        vault = %report.vault_fingerprint.short,
        moved_aside = ?report.moved_aside,
        "this host joined the vault as a device"
    );
    let pull_error = Box::pin(pull(
        &transport,
        credentials_dir,
        &mut vault,
        &options.passphrase,
    ))
    .await;
    vault.lock();
    joined(join, credentials_dir, &report, pull_error)
}

/// The pass of a host that is a device: nothing, unless the first pull after
/// the join failed, which is retried until it completes.
async fn already_joined(
    join: &DeclaredVaultJoin,
    credentials_dir: &Path,
    vault: &mut Vault,
    options: &JoinOptions,
    previous: Option<VaultJoinStatus>,
) -> VaultJoinOutcome {
    let retry_pull = previous.as_ref().is_some_and(|status| {
        status.state == VaultJoinState::Joined && status.pulled == Some(false)
    });
    if !retry_pull {
        if previous.as_ref().is_none_or(|status| status.state != VaultJoinState::Joined) {
            let device_id = vault.read_this_device().ok().map(|device| device.id);
            let vault_fingerprint = vault.vault_fingerprint().ok().map(|fp| fp.short);
            save_status(
                credentials_dir,
                VaultJoinStatus {
                    server: join.url.clone(),
                    catalog_name: join.catalog_name.clone(),
                    state: VaultJoinState::Joined,
                    updated_at_ms: chrono::Utc::now().timestamp_millis(),
                    request: None,
                    pinned_vault_fingerprint: None,
                    device_id,
                    vault_fingerprint,
                    moved_aside: None,
                    pulled: None,
                    last_error: None,
                    held_key_dangling: None,
                    pinned_to_held_roster: None,
                    unpinned: false,
                },
            );
        }
        return VaultJoinOutcome::AlreadyJoined;
    }
    let Some(previous) = previous else {
        return VaultJoinOutcome::AlreadyJoined;
    };
    let transport = match transport_for(join, credentials_dir).await {
        Ok(transport) => transport,
        Err(message) => return retried_pull(credentials_dir, previous, Some(message)),
    };
    if let Err(error) = vault.unlock(&options.passphrase) {
        let message = format!("unlock the joined vault: {error}");
        return retried_pull(credentials_dir, previous, Some(message));
    }
    let pull_error = Box::pin(pull(
        &transport,
        credentials_dir,
        vault,
        &options.passphrase,
    ))
    .await;
    vault.lock();
    retried_pull(credentials_dir, previous, pull_error)
}

/// Record the outcome of a retried first pull.
fn retried_pull(
    credentials_dir: &Path,
    previous: VaultJoinStatus,
    pull_error: Option<String>,
) -> VaultJoinOutcome {
    let outcome = VaultJoinOutcome::Joined {
        device_id: previous.device_id.clone().unwrap_or_default(),
        vault_fingerprint: previous.vault_fingerprint.clone().unwrap_or_default(),
        moved_aside: previous.moved_aside.clone(),
        pull_error: pull_error.clone(),
    };
    save_status(
        credentials_dir,
        VaultJoinStatus {
            pulled: Some(pull_error.is_none()),
            last_error: pull_error,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            ..previous
        },
    );
    outcome
}

/// Pull and materialize the vault's accounts, as the daemon's background pass
/// does (§3.6.2). `None` on success, else why it failed.
async fn pull(
    transport: &VaultSyncTransport,
    credentials_dir: &Path,
    vault: &mut Vault,
    passphrase: &str,
) -> Option<String> {
    let credentials_config = ah_credentials::CredentialsConfig {
        storage_path: Some(credentials_dir.to_path_buf()),
        ..Default::default()
    };
    let client = crate::credentials::sync::with_entry_merger(
        VaultSyncClient::new(transport.clone()),
        &credentials_config,
    );
    match Box::pin(crate::credentials::sync::run_background_pass(
        &client,
        &credentials_config,
        vault,
        Some(passphrase),
    ))
    .await
    {
        Ok(report) => {
            info!(
                component = "ah-fleet-vault-join",
                pulled = report.sync.pulled.len(),
                materialized = report.bridge.materialized.len(),
                "pulled the joined vault's credentials"
            );
            None
        }
        Err(error) => {
            let message = format!("pull the joined vault: {error:#}");
            warn!(component = "ah-fleet-vault-join", error = %message, "the first pull failed");
            Some(message)
        }
    }
}

/// Record and log a request that waits for its approval.
fn pending(
    join: &DeclaredVaultJoin,
    credentials_dir: &Path,
    prepared: &crate::credentials::device_enrollment::PreparedJoin,
    replaced_expired: bool,
    options: &JoinOptions,
) -> VaultJoinOutcome {
    let request = request_status(&prepared.request, prepared.posted_at_ms);
    let vault = Vault::open(credentials_dir);
    let pin = vault
        .pending_enrollment()
        .ok()
        .flatten()
        .and_then(|saved| saved.expect_vault_fingerprint)
        .or_else(|| options.expect_vault_fingerprint.clone());
    let pinned = prepared.is_pinned(options);
    let status = VaultJoinStatus {
        server: join.url.clone(),
        catalog_name: join.catalog_name.clone(),
        state: VaultJoinState::Pending,
        updated_at_ms: chrono::Utc::now().timestamp_millis(),
        request: Some(request.clone()),
        pinned_vault_fingerprint: pin,
        device_id: None,
        vault_fingerprint: None,
        moved_aside: None,
        pulled: None,
        last_error: None,
        held_key_dangling: prepared.held_key_missing.then(|| vault.paths().umk_file()),
        pinned_to_held_roster: Some(prepared.pinned_signed_devices()).filter(|n| *n > 0),
        unpinned: !pinned,
    };
    save_status(credentials_dir, status);
    VaultJoinOutcome::Pending {
        fingerprint: request.fingerprint,
        phrase: request.fingerprint_phrase,
        posted: prepared.origin == RequestOrigin::Posted,
        replaced_expired,
        pinned,
        held_key_missing: prepared.held_key_missing,
    }
}

/// Record a completed join.
fn joined(
    join: &DeclaredVaultJoin,
    credentials_dir: &Path,
    report: &JoinReport,
    pull_error: Option<String>,
) -> VaultJoinOutcome {
    save_status(
        credentials_dir,
        VaultJoinStatus {
            server: join.url.clone(),
            catalog_name: join.catalog_name.clone(),
            state: VaultJoinState::Joined,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            request: None,
            pinned_vault_fingerprint: None,
            device_id: Some(report.device_id.clone()),
            vault_fingerprint: Some(report.vault_fingerprint.short.clone()),
            moved_aside: report.moved_aside.clone(),
            pulled: Some(pull_error.is_none()),
            last_error: pull_error.clone(),
            held_key_dangling: None,
            pinned_to_held_roster: None,
            unpinned: !report.pinned,
        },
    );
    VaultJoinOutcome::Joined {
        device_id: report.device_id.clone(),
        vault_fingerprint: report.vault_fingerprint.short.clone(),
        moved_aside: report.moved_aside.clone(),
        pull_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A per-test log (AGENTS.md), kept only when the test fails.
    struct TestLog(PathBuf);

    impl TestLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-cli-vault-join-{name}-{}.log",
                std::process::id()
            ));
            let _ = std::fs::write(&path, format!("{name}\n"));
            Self(path)
        }

        fn record(&self, line: impl AsRef<str>) {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.0) {
                let _ = writeln!(file, "{}", line.as_ref());
            }
        }

        fn context(&self) -> String {
            let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
            format!("log: {} ({size} bytes)", self.0.display())
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }

    fn parse(servers: serde_json::Value) -> (Option<DeclaredVaultJoin>, Vec<DeclarationError>) {
        let servers = servers.as_object().cloned().unwrap_or_default();
        let servers: BTreeMap<&String, &serde_json::Value> = servers.iter().collect();
        parse_declarations(&servers)
    }

    const PIN: &str = "ABCD:EF01:2345:6789";

    #[test]
    #[serial_test::parallel(env)]
    fn a_complete_declaration_parses() {
        let log = TestLog::new("complete");
        let (join, errors) = parse(json!({
            "hub": {
                "url": "https://hub.example", "auth_mode": "api_key",
                "api_key_file": "/run/secrets/hub.key", "enroll": true,
                "join_vault": true, "vault_fingerprint": PIN, "device_name": " builder ",
            },
            "other": { "url": "https://other.example", "auth_mode": "oauth2" },
        }));
        log.record(format!("{join:?} {errors:?}"));
        assert!(errors.is_empty(), "{}", log.context());
        assert_eq!(
            join,
            Some(DeclaredVaultJoin {
                catalog_name: "hub".to_string(),
                url: "https://hub.example".to_string(),
                vault_fingerprint: Some(PIN.to_string()),
                device_name: Some("builder".to_string()),
                api_key_file: Some(PathBuf::from("/run/secrets/hub.key")),
            })
        );

        // A session-backed entry (`ah login`) needs no key file.
        let (join, errors) = parse(json!({
            "hub": { "url": "https://hub.example", "auth_mode": "oauth2", "join_vault": true },
        }));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(join.and_then(|join| join.api_key_file), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn absent_false_or_disabled_declares_nothing() {
        for entry in [
            json!({ "url": "https://h.example", "auth_mode": "api_key", "api_key_file": "/k" }),
            json!({ "url": "https://h.example", "auth_mode": "api_key", "api_key_file": "/k",
                    "join_vault": false }),
            json!({ "url": "https://h.example", "auth_mode": "api_key", "api_key_file": "/k",
                    "join_vault": true, "enabled": false, "vault_fingerprint": "zz" }),
        ] {
            let (join, errors) = parse(json!({ "hub": entry }));
            assert!(join.is_none() && errors.is_empty(), "{join:?} {errors:?}");
        }
    }

    /// Each refusal names the key at fault and never quotes the value.
    #[test]
    #[serial_test::parallel(env)]
    fn refusals_name_the_key_and_never_quote_the_value() {
        let log = TestLog::new("refusals");
        let base = || {
            json!({ "url": "https://hub.example", "auth_mode": "api_key",
                    "api_key_file": "/k", "join_vault": true })
        };
        let with = |key: &str, value: serde_json::Value| {
            let mut entry = base();
            entry[key] = value;
            entry
        };
        let cases = [
            (
                with("join_vault", json!("secret-yes-value")),
                "`join_vault` must be a boolean",
            ),
            (
                with("vault_fingerprint", json!("secret-short-value")),
                "`vault_fingerprint` must be",
            ),
            (
                with("vault_fingerprint", json!(1234)),
                "`vault_fingerprint` must be",
            ),
            (with("device_name", json!("   ")), "`device_name` must be"),
            (
                with("device_name", json!("secret\nname-value")),
                "`device_name` must be",
            ),
            (
                with("device_name", json!("x".repeat(65))),
                "`device_name` must be",
            ),
            (
                with("api_key", json!("secret-inline-key-value")),
                "inline `api_key`",
            ),
            (
                json!({ "url": "https://hub.example", "auth_mode": "api_key", "join_vault": true }),
                "requires `api_key_file`",
            ),
            (
                json!({ "url": "https://hub.example", "auth_mode": "secret-mode-value",
                        "join_vault": true }),
                "does not parse",
            ),
            (
                json!({ "url": "https://hub.example", "auth_mode": "api_key", "api_key_file": "/k",
                        "vault_fingerprint": "secret-pin-value" }),
                "`vault_fingerprint` is set without `join_vault = true`",
            ),
            (
                json!({ "url": "https://hub.example", "auth_mode": "api_key", "api_key_file": "/k",
                        "device_name": "secret-device-value" }),
                "`device_name` is set without `join_vault = true`",
            ),
        ];
        for (entry, expected) in cases {
            let (join, errors) = parse(json!({ "hub": entry }));
            log.record(format!("{expected}: {errors:?}"));
            assert!(join.is_none(), "{expected}: {}", log.context());
            assert_eq!(errors.len(), 1, "{expected}: {}", log.context());
            let message = &errors[0].message;
            assert!(message.contains(expected), "{message} ({})", log.context());
            assert!(!message.contains("secret"), "a value was quoted: {message}");
            assert!(message.contains("server 'hub'"), "{message}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn several_servers_declaring_a_join_honour_none() {
        let entry = json!({ "url": "https://a.example", "auth_mode": "api_key",
                            "api_key_file": "/k", "join_vault": true });
        let mut other = entry.clone();
        other["url"] = json!("https://b.example");
        let (join, errors) = parse(json!({ "a": entry, "b": other }));
        assert!(join.is_none());
        assert_eq!(errors.len(), 2, "{errors:?}");
        for error in &errors {
            assert!(
                error.message.contains("several servers (a, b)"),
                "{error:?}"
            );
        }
    }

    /// A pending request is checked every 30 s; failures back off from 30 s,
    /// doubling up to 30 minutes; a settled host runs no pass.
    #[test]
    #[serial_test::parallel(env)]
    fn the_schedule_polls_a_pending_request_and_backs_off_failures() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runner = Runner::default();
        assert!(runner.due(dir.path()), "the first pass is due at once");
        runner.after(&VaultJoinOutcome::Failed("x".to_string()), dir.path());
        let first = runner.next_delay().expect("scheduled");
        assert!(first <= RETRY_BASE && first > RETRY_BASE - Duration::from_secs(5));
        runner.after(&VaultJoinOutcome::Failed("x".to_string()), dir.path());
        let second = runner.next_delay().expect("scheduled");
        assert!(second > RETRY_BASE, "doubled: {second:?}");
        for _ in 0..20 {
            runner.after(&VaultJoinOutcome::Failed("x".to_string()), dir.path());
        }
        assert!(runner.next_delay().expect("scheduled") <= RETRY_MAX);

        runner.after(
            &VaultJoinOutcome::Pending {
                fingerprint: PIN.to_string(),
                phrase: "alpha bravo".to_string(),
                posted: true,
                replaced_expired: false,
                pinned: true,
                held_key_missing: false,
            },
            dir.path(),
        );
        let pending = runner.next_delay().expect("scheduled");
        assert!(pending <= PENDING_POLL && pending > PENDING_POLL - Duration::from_secs(5));
        assert!(!runner.due(dir.path()));
        assert!(runner.unsettled());

        runner.after(&VaultJoinOutcome::AlreadyJoined, dir.path());
        assert!(!runner.unsettled());
        assert!(!runner.due(dir.path()), "a settled host runs no pass");
        // A changed membership file (a deployment put a copy back) unsettles it.
        let vault_dir = dir.path().join("vault");
        std::fs::create_dir_all(&vault_dir).expect("mkdir");
        std::fs::write(vault_dir.join("umk.json"), b"{}").expect("write");
        assert!(runner.due(dir.path()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_status_line_shows_the_fingerprint_and_the_command() {
        let status = VaultJoinStatus {
            server: "https://hub.example".to_string(),
            catalog_name: "hub".to_string(),
            state: VaultJoinState::Pending,
            updated_at_ms: 0,
            request: Some(PendingRequestStatus {
                device_id: "dev-1".to_string(),
                device_name: "builder".to_string(),
                fingerprint: PIN.to_string(),
                fingerprint_phrase: "alpha bravo charlie delta".to_string(),
                posted_at_ms: 0,
                expires_at_ms: RELAY_REQUEST_LIFETIME_MS,
            }),
            pinned_vault_fingerprint: Some("0123456789abcdef0123".to_string()),
            device_id: None,
            vault_fingerprint: None,
            moved_aside: None,
            pulled: None,
            last_error: None,
            held_key_dangling: None,
            pinned_to_held_roster: None,
            unpinned: false,
        };
        let line = status.status_line();
        assert!(line.contains(PIN), "{line}");
        assert!(line.contains("alpha bravo charlie delta"), "{line}");
        assert!(
            line.contains(&format!("ah credentials device approve {PIN}")),
            "{line}"
        );
        assert!(line.contains("1970-01-01T01:00:00Z"), "{line}");
        assert!(
            line.contains("pinned to the vault 0123:4567:89AB:CDEF"),
            "{line}"
        );
        let json = status.to_json();
        assert_eq!(
            json["approve_command"],
            format!("ah credentials device approve {PIN}")
        );
        assert_eq!(json["state"], "pending");
    }
}

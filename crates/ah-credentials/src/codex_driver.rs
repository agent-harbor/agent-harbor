// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The unattended re-login driver protocol, AH side (CXR M7,
//! `specs/Codex-OAuth-Refresh.md` § Unattended Re-Login Driver Interface, CXR-AREQ8).
//!
//! AH runs a driver as a child process and speaks `ah.codex-relogin.v1` over its stdin
//! and stdout. AH ships no driver. The protocol is the boundary: an out-of-band driver
//! implements it, and AH trusts nothing the driver returns until it has validated it.
//!
//! What this module does not do, by the AUP boundary and the open NEEDS-DECISION on
//! unattended use: it sends no factor material (only labels and kinds, no handles), it
//! generates no code, and it submits nothing to a provider page. It is not called from the
//! daemon tick. The driver is reachable only from code that passes its path explicitly.
//!
//! Every exit outcome, and every validation failure, leaves the custody record unchanged
//! except a committed, validated result.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::codex_account::{CodexAccountState, CodexRecordError, CodexRecordStore};
use crate::codex_device::{DeviceFlow, build_relogin_record};
use crate::codex_oauth::{
    CodexOAuthError, RefreshResponse, TokenEndpoint, validate_refresh_response,
};

/// The protocol identifier both sides must send and check.
pub const PROTOCOL: &str = "ah.codex-relogin.v1";
/// Largest stdout the driver may produce. A result is a few kilobytes.
pub const MAX_STDOUT_BYTES: usize = 64 * 1024;
/// The only variable the child receives. A fixed system path, never AH's own.
const CHILD_PATH: &str = "/run/current-system/sw/bin:/usr/bin:/bin";
/// Poll interval while waiting for the child.
const POLL: Duration = Duration::from_millis(20);

/// The exit codes the protocol defines (spec, § Result).
pub mod exit {
    pub const OK: i32 = 0;
    /// A human step is needed (for example, a factor the driver does not hold).
    pub const HUMAN_STEP: i32 = 10;
    /// The provider rejected the factor.
    pub const FACTOR_REJECTED: i32 = 11;
    /// A transient failure. Back off and retry later.
    pub const TRANSIENT: i32 = 12;
    /// The request or protocol version is not supported.
    pub const UNSUPPORTED: i32 = 13;
}

/// A factor the driver may be asked about. The label and kind only. No handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FactorRef {
    pub label: String,
    pub kind: String,
}

/// The request AH writes to the driver's stdin.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DriverRequest {
    pub protocol: &'static str,
    pub account: String,
    pub expected_account_id: String,
    pub expected_generation: u64,
    pub issuer: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub scopes: String,
    pub state: String,
    pub deadline: DateTime<Utc>,
    pub factors: Vec<FactorRef>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct DriverTokens {
    id_token: String,
    access_token: String,
    refresh_token: String,
    account_id: String,
}

/// The result the driver writes to stdout on exit 0. Any field not listed is refused.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverResult {
    pub protocol: String,
    pub status: String,
    pub state: String,
    tokens: DriverTokens,
}

/// What one driver run did to the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverOutcome {
    /// A validated login was committed. `plan` is the plan from the new id token.
    Relogged {
        generation: u64,
        plan: Option<String>,
    },
    /// Exit 10: the account stays in needs-reauth until a human acts.
    HumanStepNeeded,
    /// Exit 11: the provider rejected the factor. No retry.
    FactorRejected,
    /// Exit 12, a timeout, or a child that could not be started: retry later.
    Transient(String),
    /// Exit 13: the driver does not support this request.
    Unsupported,
    /// The driver returned something AH will not accept. Nothing was committed.
    Rejected(String),
    /// The record moved while the driver ran. The result is discarded.
    Stale,
}

#[derive(Debug, Error)]
pub enum DriverError {
    #[error("the driver path must be an absolute path to an existing file")]
    DriverPath,
    #[error("the account is not in needs-reauth; the driver is not run")]
    NotNeedsReauth,
    #[error(transparent)]
    Store(#[from] CodexRecordError),
    #[error(transparent)]
    OAuth(CodexOAuthError),
}

/// Checks a driver path before anything is run: absolute, and an existing file.
pub fn check_driver_path(path: &Path) -> Result<PathBuf, DriverError> {
    if !path.is_absolute() || !path.is_file() {
        return Err(DriverError::DriverPath);
    }
    Ok(path.to_path_buf())
}

/// Validates a driver result against its request (spec, § AH validation before commit).
///
/// Returns the tokens as a refresh response when everything holds, and an explanation
/// otherwise. The generation fence is checked at commit time, not here.
pub fn validate_result(
    result: DriverResult,
    request: &DriverRequest,
) -> Result<RefreshResponse, String> {
    if result.protocol != PROTOCOL {
        return Err("protocol mismatch".into());
    }
    if result.state != request.state {
        return Err("state does not match the request".into());
    }
    if result.status != "ok" {
        return Err("status is not ok".into());
    }
    if result.tokens.account_id != request.expected_account_id {
        return Err("account id does not match the request".into());
    }
    if result.tokens.refresh_token.trim().is_empty() {
        return Err("no refresh token returned".into());
    }
    Ok(RefreshResponse {
        access_token: result.tokens.access_token,
        token_type: Some("bearer".into()),
        id_token: Some(result.tokens.id_token),
        refresh_token: Some(result.tokens.refresh_token),
        expires_in: None,
    })
}

/// The child's exit, after the deadline logic.
struct ChildRun {
    code: Option<i32>,
    stdout: Vec<u8>,
    timed_out: bool,
}

/// Starts the driver. A file that was written just before the spawn can report "text file
/// busy" while another thread's fork still holds it open, so that one error is retried briefly.
fn spawn_with_retry(path: &Path) -> std::io::Result<std::process::Child> {
    let mut attempts = 0;
    loop {
        let spawned = Command::new(path)
            // A fixed system PATH and nothing else. The driver must not see AH's environment,
            // and without a PATH the standard tools it runs are not found.
            .env_clear()
            .env("PATH", CHILD_PATH)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempts < 10 => {
                attempts += 1;
                std::thread::sleep(POLL);
            }
            other => return other,
        }
    }
}

/// Runs the driver with a scrubbed environment, writes the request, reads stdout capped at
/// [`MAX_STDOUT_BYTES`], and kills the child at the deadline.
fn run_child(path: &Path, request: &[u8], timeout: Duration) -> std::io::Result<ChildRun> {
    let mut child = spawn_with_retry(path)?;
    {
        let mut stdin = child.stdin.take().expect("stdin was piped");
        stdin.write_all(request)?;
    }
    let mut stdout = child.stdout.take().expect("stdout was piped");
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        // One byte past the cap, so an oversized output is detectable.
        let _ = (&mut stdout).take(MAX_STDOUT_BYTES as u64 + 1).read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let stdout = reader.join().unwrap_or_default();
            return Ok(ChildRun {
                code: status.code(),
                stdout,
                timed_out: false,
            });
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            // Not joined: a grandchild can keep stdout open after the kill, and that must not
            // hold the caller. The reader ends on its own once the pipe closes.
            drop(reader);
            return Ok(ChildRun {
                code: None,
                stdout: Vec::new(),
                timed_out: true,
            });
        }
        std::thread::sleep(POLL);
    }
}

/// Runs the driver to re-login an account that is in `needs-reauth`.
///
/// Preconditions are checked before the child starts: this host is the authorised
/// refresher, the account is in `needs-reauth`, and the driver path is absolute and a
/// file. A validated result is committed as a new login (new family, generation fence).
pub async fn run_relogin_driver(
    store: &CodexRecordStore,
    endpoint: &TokenEndpoint,
    driver: &Path,
    account: &str,
    factors: &[FactorRef],
    now: DateTime<Utc>,
    timeout: Duration,
) -> Result<DriverOutcome, DriverError> {
    let driver = check_driver_path(driver)?;
    let current = store
        .load(account)?
        .ok_or_else(|| CodexRecordError::NotFound(account.to_string()))?;
    if !store.is_authorised_refresher(&current) {
        return Err(CodexRecordError::NotAuthorisedRefresher {
            account: account.to_string(),
            host: store.host().to_string(),
        }
        .into());
    }
    if current.state != CodexAccountState::NeedsReauth {
        return Err(DriverError::NotNeedsReauth);
    }
    let flow = DeviceFlow::from_token_endpoint(endpoint).map_err(DriverError::OAuth)?;
    let request = DriverRequest {
        protocol: PROTOCOL,
        account: account.to_string(),
        expected_account_id: current.account_id.clone(),
        expected_generation: current.generation,
        issuer: flow.issuer().to_string(),
        client_id: endpoint.client_id().to_string(),
        redirect_uri: flow.redirect_uri(),
        scopes: String::new(),
        state: Uuid::new_v4().to_string(),
        deadline: now + chrono::Duration::from_std(timeout).unwrap_or(chrono::Duration::zero()),
        factors: factors.to_vec(),
    };
    let body = serde_json::to_vec(&request).map_err(|_| {
        DriverError::OAuth(CodexOAuthError::InvalidResponse(
            "request is not serialisable",
        ))
    })?;

    let run_path = driver.clone();
    let run = tokio::task::spawn_blocking(move || run_child(&run_path, &body, timeout))
        .await
        .map_err(|_| DriverError::OAuth(CodexOAuthError::InvalidResponse("driver task failed")))?;
    let run = match run {
        Ok(run) => run,
        Err(e) => {
            return Ok(DriverOutcome::Transient(format!(
                "driver did not start: {e}"
            )));
        }
    };
    if run.timed_out {
        return Ok(DriverOutcome::Transient("driver timed out".into()));
    }

    match run.code {
        Some(exit::OK) => {}
        Some(exit::HUMAN_STEP) => return Ok(DriverOutcome::HumanStepNeeded),
        Some(exit::FACTOR_REJECTED) => return Ok(DriverOutcome::FactorRejected),
        Some(exit::TRANSIENT) => {
            return Ok(DriverOutcome::Transient("driver reported transient".into()));
        }
        Some(exit::UNSUPPORTED) => return Ok(DriverOutcome::Unsupported),
        other => {
            return Ok(DriverOutcome::Transient(format!(
                "driver exited with {other:?}"
            )));
        }
    }

    if run.stdout.len() > MAX_STDOUT_BYTES {
        return Ok(DriverOutcome::Rejected(
            "result exceeds the size cap".into(),
        ));
    }
    let result: DriverResult = match serde_json::from_slice(&run.stdout) {
        Ok(result) => result,
        Err(_) => {
            return Ok(DriverOutcome::Rejected(
                "result is not a valid driver result".into(),
            ));
        }
    };
    let response = match validate_result(result, &request) {
        Ok(response) => response,
        Err(why) => return Ok(DriverOutcome::Rejected(why)),
    };
    let validated = match validate_refresh_response(response, &current.account_id, now) {
        Ok(v) => v,
        Err(e) => return Ok(DriverOutcome::Rejected(format!("tokens refused: {e}"))),
    };
    let next = build_relogin_record(&current, validated, now);
    match store.commit_new_login(account, current.generation, next) {
        Ok(committed) => Ok(DriverOutcome::Relogged {
            generation: committed.generation,
            plan: committed.plan,
        }),
        Err(CodexRecordError::GenerationConflict { .. }) => Ok(DriverOutcome::Stale),
        Err(e) => Err(e.into()),
    }
}

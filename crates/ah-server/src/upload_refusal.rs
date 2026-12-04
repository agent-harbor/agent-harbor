// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a hub's answer to a recording upload means, for both of the daemon's
//! upload paths: the [`crate::uploader::AhrUploader`] of a daemon started with
//! `--remote-server`, and the [`crate::direct_upstream`] workers of the
//! `[servers.<name>]` catalog (FHA-M5, plan
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`;
//! `specs/Configuration.md` § `[hub]`).
//!
//! A hub answers `401`, `403` and `404` for a while after a cutover that has
//! not yet brought over the API key or the session row an upload names. So
//! those answers are retried for the cutover window (`[hub] cutover-buffer`,
//! [`DEFAULT_CUTOVER_BUFFER`]), timed by a [`RefusalStreak`]. A refusal that
//! outlasts the window, and any other `4xx` (the request itself is wrong),
//! stop the session's upload visibly: an error log and an [`UploadStopped`]
//! marker beside the session's recording (`<events.ahr>.upload-stopped`,
//! [`upload_stopped`]).
//!
//! Both paths classify an answer here, so they cannot drift apart. What each
//! path then does with a class is its own: a credential that cannot be had
//! ([`Failure::NoCredential`]) ends an `AhrUploader` session's upload, while a
//! `direct_upstream` worker retries it, since there it is a fact about the
//! server's connection and not about one session.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_rest_client::RestClientError;
use serde::{Deserialize, Serialize};

/// How long `401`, `403` and `404` are retried before a session's upload
/// stops: the default of `[hub] cutover-buffer`, the longest hub stop a
/// deployment's cutover may take (FHA-AREQ5).
pub const DEFAULT_CUTOVER_BUFFER: Duration = ah_config_types::hub::DEFAULT_CUTOVER_BUFFER;

/// What a failed upload request means for the session's upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// A network failure, an unreadable answer or a `5xx`: retried with
    /// backoff, without a limit.
    Transient,
    /// `401`, `403` or `404`, which a hub answers for a while after a
    /// cutover: retried with backoff for the cutover window.
    RefusedForNow(u16),
    /// Any other `4xx`: the request itself is wrong, and retrying cannot help.
    Final(u16),
    /// No credential can be had: a refused renewal (the hub issued no
    /// recording-upload token) or a credential that cannot be encoded.
    NoCredential,
}

/// The class of `err` (see the module documentation).
pub fn classify_failure(err: &RestClientError) -> Failure {
    match err {
        RestClientError::ServerError { status, .. }
            if matches!(status.as_u16(), 401 | 403 | 404) =>
        {
            Failure::RefusedForNow(status.as_u16())
        }
        RestClientError::ServerError { status, .. } if status.is_client_error() => {
            Failure::Final(status.as_u16())
        }
        RestClientError::Auth(_) => Failure::NoCredential,
        _ => Failure::Transient,
    }
}

/// The run of cutover refusals ([`Failure::RefusedForNow`]) a session's upload
/// is in: when it began. It is kept in memory, so a daemon restarted during a
/// cutover times the window again from its first refusal; a restart loses
/// nothing either way, since the frames stay on disk.
#[derive(Debug, Default, Clone, Copy)]
pub struct RefusalStreak {
    since: Option<Instant>,
}

/// What the latest refusal of a streak means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Inside the cutover window: retry. `for_how_long` is the streak so far.
    Retry { for_how_long: Duration },
    /// The streak has lasted longer than the window: stop.
    Stop { for_how_long: Duration },
}

impl RefusalStreak {
    /// Count one more refusal, starting the streak if none is running.
    pub fn refused(&mut self, window: Duration) -> Refused {
        let since = *self.since.get_or_insert_with(Instant::now);
        let for_how_long = since.elapsed();
        if for_how_long > window {
            Refused::Stop { for_how_long }
        } else {
            Refused::Retry { for_how_long }
        }
    }

    /// The hub accepted the upload: end the streak. True when one was running.
    pub fn accepted(&mut self) -> bool {
        self.since.take().is_some()
    }

    /// Whether a streak is running.
    pub fn is_running(&self) -> bool {
        self.since.is_some()
    }
}

/// The reason an upload stopped after a refusal streak outlasted the window.
pub fn window_exceeded_reason(status: u16, for_how_long: Duration, window: Duration) -> String {
    format!(
        "the hub answered {status} for {}s, longer than the cutover window of {}s",
        for_how_long.as_secs(),
        window.as_secs()
    )
}

/// Why and when a session's upload stopped for good: written beside the
/// session's recording as `<events.ahr>.upload-stopped`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UploadStopped {
    /// The HTTP status of the last refusal, when the hub answered one.
    pub status: Option<u16>,
    /// What stopped it, in words.
    pub reason: String,
    /// When it stopped (RFC 3339).
    pub stopped_at: String,
    /// The last sequence number the hub acknowledged: the producer's
    /// sequence number for the `AhrUploader`, the count of acknowledged
    /// records of `events.ahr` for a connected server.
    pub acknowledged_seq: u64,
    /// The connected server (`[servers.<name>]`) whose upload stopped; absent
    /// for the `--remote-server` uploader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// Where the `--remote-server` uploader's spool keeps the frames the hub
    /// has not acknowledged (`<recordings>/<session>/events.ahr.upload.*`;
    /// `crate::upload_spool`), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spool: Option<String>,
}

impl UploadStopped {
    /// A stop happening now.
    pub fn now(status: Option<u16>, reason: String, acknowledged_seq: u64) -> Self {
        Self {
            status,
            reason,
            stopped_at: chrono::Utc::now().to_rfc3339(),
            acknowledged_seq,
            server: None,
            spool: None,
        }
    }
}

fn stopped_path_for(recordings_dir: &Path, session_id: &str) -> PathBuf {
    let events = recordings_dir.join(session_id).join("events.ahr");
    let mut s = events.into_os_string();
    s.push(".upload-stopped");
    PathBuf::from(s)
}

/// Why a session's upload stopped for good, if it did: the
/// `<events.ahr>.upload-stopped` marker either upload path writes (see the
/// module documentation). For whatever shows a session's state.
pub fn upload_stopped(recordings_dir: &Path, session_id: &str) -> Option<UploadStopped> {
    if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
        return None;
    }
    let raw = std::fs::read_to_string(stopped_path_for(recordings_dir, session_id)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Write `stopped` as the session's `<events.ahr>.upload-stopped` marker
/// (atomically: a reader sees the old marker or the new one).
pub fn write_upload_stopped(
    recordings_dir: &Path,
    session_id: &str,
    stopped: &UploadStopped,
) -> std::io::Result<()> {
    if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a session id",
        ));
    }
    write_json_atomic(&stopped_path_for(recordings_dir, session_id), stopped)
}

/// Remove the session's `<events.ahr>.upload-stopped` marker: its upload has
/// resumed. A marker that is already gone is not an error.
pub fn remove_upload_stopped(recordings_dir: &Path, session_id: &str) -> std::io::Result<()> {
    if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
        return Ok(());
    }
    match std::fs::remove_file(stopped_path_for(recordings_dir, session_id)) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Write `value` as JSON to `path` through a temporary file and a rename.
pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let body = serde_json::to_string(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(code: u16) -> RestClientError {
        RestClientError::ServerError {
            status: reqwest::StatusCode::from_u16(code).unwrap(),
            details: Box::new(ah_rest_api_contract::ProblemDetails {
                problem_type: "about:blank".into(),
                title: "refused".into(),
                status: Some(code),
                detail: String::new(),
                errors: Default::default(),
            }),
        }
    }

    #[test]
    fn a_cutovers_refusals_are_retried_and_a_bad_request_is_final() {
        for code in [401, 403, 404] {
            assert_eq!(
                classify_failure(&server(code)),
                Failure::RefusedForNow(code),
                "{code}"
            );
        }
        for code in [400, 409, 410, 413, 422] {
            assert_eq!(
                classify_failure(&server(code)),
                Failure::Final(code),
                "{code}"
            );
        }
        for code in [500, 502, 503] {
            assert_eq!(
                classify_failure(&server(code)),
                Failure::Transient,
                "{code}"
            );
        }
    }

    #[test]
    fn a_streak_stops_only_past_its_window_and_ends_when_accepted() {
        let mut streak = RefusalStreak::default();
        assert!(!streak.is_running());
        assert!(matches!(
            streak.refused(Duration::from_secs(60)),
            Refused::Retry { .. }
        ));
        assert!(streak.is_running());
        std::thread::sleep(Duration::from_millis(20));
        assert!(matches!(
            streak.refused(Duration::from_millis(5)),
            Refused::Stop { .. }
        ));
        assert!(streak.accepted());
        assert!(!streak.accepted());
        // A new streak times its window from its own first refusal.
        assert!(matches!(
            streak.refused(Duration::from_millis(5)),
            Refused::Retry { .. }
        ));
    }

    #[test]
    fn the_marker_round_trips_and_an_older_one_reads_without_a_server() {
        let tmp = tempfile::tempdir().unwrap();
        let mut stopped = UploadStopped::now(Some(403), "refused".into(), 7);
        stopped.server = Some("hub".into());
        write_upload_stopped(tmp.path(), "s-1", &stopped).unwrap();
        assert_eq!(upload_stopped(tmp.path(), "s-1"), Some(stopped));
        let older = r#"{"status":404,"reason":"r","stopped_at":"2026-12-02T00:00:00Z","acknowledged_seq":3}"#;
        std::fs::create_dir_all(tmp.path().join("s-2")).unwrap();
        std::fs::write(stopped_path_for(tmp.path(), "s-2"), older).unwrap();
        assert_eq!(upload_stopped(tmp.path(), "s-2").unwrap().server, None);
        assert!(upload_stopped(tmp.path(), "../s-1").is_none());
    }
}

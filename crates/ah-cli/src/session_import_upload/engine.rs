// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Registering one converted session and uploading its recording
//! (`specs/Fleet-Session-Archive.md` §3, "Registration", "Native-file check",
//! "Recording generation" and "Upload format").
//!
//! [`upload_converted_session`] registers the session
//! (`POST /api/v1/sessions/import`) and follows the server's action:
//!
//! - `verify`: register again, with `native_prefix` over the length the
//!   server stored;
//! - `created`, `reimport`: upload every frame;
//! - `append`, `unchanged`: upload the frames past `acknowledged_seq`, which
//!   for `unchanged` resumes an upload a killed run left unfinished (the
//!   values are stored at registration, before the upload);
//!
//! then finalizes at the server's high-water mark, unless the caller defers
//! the finalize of a growth ([`UploadOptions::defer_growth_finalize`]; §3
//! "Finalize of a grown session"): after `append` or `unchanged` the
//! recording is then left open with every frame acknowledged. `created` and
//! `reimport` always finalize. Every append and the finalize name the
//! registration's `recording_generation`. A `409` naming
//! another generation means a later registration superseded this upload: it
//! stops, registers again from the start (without a prefix, so the server's
//! stored values decide) and follows the new action. A `409` of a lost
//! compare-and-set is registered again too. Frames the server already holds
//! are never sent, and those sent twice (an append whose answer was lost) are
//! dropped by the server at or below its high-water mark, so a resumed upload
//! never duplicates an event.

use std::time::Duration;

use ah_recorder::format::Record;
use ah_rest_api_contract::{
    ImportParentRelation, NativePrefix, RECORDING_APPEND_MAX_BODY_BYTES, RecordingAppendRequest,
    RecordingFinalizeRequest, SessionImportAction, SessionImportRequest, SessionImportResponse,
    VcsInfo,
};
use ah_rest_client::{RestClient, RestClientError};
use reqwest::StatusCode;
use serde::Serialize;

use super::pacing::paced;
use super::throttle::RateLimiter;
use crate::session_import::{ConvertedSession, ImportFrame, ParentRelation};

/// The most frame bytes one append carries; a single frame larger than this
/// goes alone. The route accepts bodies of up to
/// [`RECORDING_APPEND_MAX_BODY_BYTES`] (64 MiB), and a converted frame is at
/// most `MAX_FRAME_PAYLOAD_BYTES` (32 MiB, `crate::session_import`), so a
/// frame alone always fits.
pub const MAX_APPEND_BYTES: usize = 1024 * 1024;

/// The most frames one append carries.
pub const MAX_APPEND_FRAMES: usize = 256;

/// Registrations one session may take before the upload gives up (each
/// `verify`, lost race and superseded upload takes one; a `429` waited out
/// by [`paced`] does not).
const MAX_REGISTRATIONS: u32 = 8;

/// Observes an upload; every method defaults to doing nothing.
///
/// The import keeps its per-file state through [`Self::registered`], and the
/// tests use the hooks to act between the steps of an upload.
#[async_trait::async_trait]
pub trait UploadHooks: Send + Sync {
    /// A registration answered `response` (any action but `verify`); the
    /// upload of its frames starts after this returns.
    async fn registered(&self, _response: &SessionImportResponse) -> anyhow::Result<()> {
        Ok(())
    }

    /// An append was acknowledged up to `acknowledged_seq`.
    async fn appended(&self, _session_id: &str, _acknowledged_seq: u64) {}
}

/// Hooks that observe nothing.
pub struct NoHooks;

#[async_trait::async_trait]
impl UploadHooks for NoHooks {}

/// What one upload needs besides the session and the client.
pub struct UploadOptions<'a> {
    /// This machine's device id (`ah_device_id`), sent with the
    /// registration; a server ignores it for a `session_import` token.
    pub device_id: Option<String>,
    /// The covered length the server stored for this session, from the
    /// per-file state: the registration then carries `native_prefix` at once
    /// instead of being answered `verify`.
    pub known_native_len: Option<u64>,
    /// The session that continued this one (a Claude Code `continued-in`
    /// record), for the server's `continues_from` link.
    pub continued_in_native_session_id: Option<String>,
    /// The Agent Harbor session of the parent, when Agent Harbor recorded it
    /// (the recorder's ledger lists the parent's native id), for the
    /// server's `parent_session_ids` link (`parent_session_id`).
    pub parent_session_id: Option<String>,
    /// Leave the recording unfinalized after an `append` or `unchanged`
    /// registration: the session only grew and its native file changed
    /// within [`crate::session_import_upload::GROWTH_FINALIZE_QUIET_PERIOD`]
    /// (Fleet-Session-Archive.md §3, "Finalize of a grown session"). The
    /// caller sets it only when its per-file state says an earlier upload of
    /// the session was finalized, so a first upload a killed run left is
    /// finalized whatever the registration answers. `created` and `reimport`
    /// finalize regardless.
    pub defer_growth_finalize: bool,
    /// The run's upload rate limit.
    pub(crate) limiter: Option<&'a RateLimiter>,
    pub hooks: &'a dyn UploadHooks,
}

impl<'a> UploadOptions<'a> {
    /// Options with no known state, no rate limit and `hooks`.
    pub fn new(hooks: &'a dyn UploadHooks) -> Self {
        Self {
            device_id: None,
            known_native_len: None,
            continued_in_native_session_id: None,
            parent_session_id: None,
            defer_growth_finalize: false,
            limiter: None,
            hooks,
        }
    }
}

/// What an upload did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UploadOutcome {
    pub session_id: String,
    /// The action of the registration whose upload completed.
    pub action: SessionImportAction,
    /// The server's high-water mark before this upload's frames.
    pub acknowledged_before: u64,
    /// The server's high-water mark after them.
    pub acknowledged_seq: u64,
    /// Whether the upload finalized the recording; `false` when the finalize
    /// of a growth was deferred.
    pub finalized: bool,
    pub frames_uploaded: u64,
    /// Frame bytes sent (the request bodies of the appends).
    pub bytes_uploaded: u64,
    pub registrations: u32,
    /// Uploads a later registration superseded (`409`, stale generation).
    pub stale_generation_retries: u32,
    /// The last registration's answer.
    pub response: SessionImportResponse,
}

/// Why an upload failed.
#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    /// The server refused a request with this status.
    #[error("the server refused the {what} with {status}: {detail}")]
    Refused {
        what: &'static str,
        status: StatusCode,
        detail: String,
    },
    #[error("{0:#}")]
    Other(anyhow::Error),
}

impl UploadError {
    /// The refusal's status, if the server refused.
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Refused { status, .. } => Some(*status),
            Self::Other(_) => None,
        }
    }
}

/// How one upload attempt ended short of completing.
enum Interrupted {
    /// A later registration superseded it.
    StaleGeneration,
    Failed(UploadError),
}

/// Register `converted` with the server of `client` and upload what it lacks
/// (see the module documentation).
///
/// # Errors
///
/// A refusal the protocol does not resolve by registering again (an older
/// converter, `403`, a malformed request, a `429` that outlasted the pacing's
/// retries), a transport failure, or more than [`MAX_REGISTRATIONS`]
/// registrations.
pub async fn upload_converted_session(
    client: &RestClient,
    converted: &ConvertedSession,
    options: &UploadOptions<'_>,
) -> Result<UploadOutcome, UploadError> {
    let mut prefix_len = options.known_native_len;
    let mut registrations = 0u32;
    let mut stale_generation_retries = 0u32;
    loop {
        registrations += 1;
        if registrations > MAX_REGISTRATIONS {
            return Err(UploadError::Other(anyhow::anyhow!(
                "gave up after {MAX_REGISTRATIONS} registrations of native session {}",
                converted.provenance.native_session_id
            )));
        }
        let request = registration_request(converted, options, prefix_len);
        // A `429` is waited out and the same registration sent again; those
        // waits are not registrations (§3 "Request limits of the import
        // routes").
        let response = match paced("registration", || {
            client.import_session_with_retry_after(&request)
        })
        .await
        {
            Ok(response) => response,
            Err(error) => {
                let error = refused("registration", error);
                if is_lost_race(&error) {
                    // A concurrent registration of the same key won the
                    // compare-and-set: register again (§3).
                    tokio::time::sleep(Duration::from_millis(100 * u64::from(registrations))).await;
                    prefix_len = None;
                    continue;
                }
                return Err(error);
            }
        };
        if response.action == SessionImportAction::Verify {
            prefix_len = Some(response.native_len);
            continue;
        }
        options.hooks.registered(&response).await.map_err(UploadError::Other)?;
        match upload_frames(client, converted, options, &response).await {
            Ok(uploaded) => {
                return Ok(UploadOutcome {
                    session_id: response.session_id.clone(),
                    action: response.action,
                    acknowledged_before: response.acknowledged_seq,
                    acknowledged_seq: uploaded.acknowledged_seq,
                    finalized: uploaded.finalized,
                    frames_uploaded: uploaded.frames,
                    bytes_uploaded: uploaded.bytes,
                    registrations,
                    stale_generation_retries,
                    response,
                });
            }
            Err(Interrupted::StaleGeneration) => {
                stale_generation_retries += 1;
                // The server's stored values may be another registration's
                // now: ask for them (`verify`) rather than assume ours.
                prefix_len = None;
            }
            Err(Interrupted::Failed(error)) => return Err(error),
        }
    }
}

/// The registration of `converted`, with `native_prefix` over `prefix_len`
/// covered bytes when the stored length is known.
fn registration_request(
    converted: &ConvertedSession,
    options: &UploadOptions<'_>,
    prefix_len: Option<u64>,
) -> SessionImportRequest {
    let provenance = &converted.provenance;
    SessionImportRequest {
        agent: provenance.agent.as_str().to_string(),
        native_session_id: provenance.native_session_id.clone(),
        device_id: options.device_id.clone(),
        origin_host: Some(provenance.origin_host.clone()),
        native_path: Some(provenance.native_path.to_string_lossy().into_owned()),
        agent_version: provenance.agent_version.clone(),
        model: provenance.model.clone(),
        cwd: provenance.cwd.clone(),
        vcs: provenance.git_branch.clone().map(|branch| VcsInfo {
            repo_url: None,
            branch: Some(branch),
            commit: None,
        }),
        started_at: provenance.first_record_at,
        ended_at: provenance.last_record_at,
        parent_native_session_id: provenance.parent_native_session_id.clone(),
        parent_relation: provenance.parent_relation.map(|relation| match relation {
            ParentRelation::SubAgent => ImportParentRelation::SubAgent,
            ParentRelation::Fork => ImportParentRelation::Fork,
        }),
        // Only beside the native id, as the server requires.
        parent_session_id: options
            .parent_session_id
            .clone()
            .filter(|_| provenance.parent_native_session_id.is_some()),
        continued_in_native_session_id: options.continued_in_native_session_id.clone(),
        converter_version: provenance.converter_version,
        native_len: converted.covered.len(),
        native_sha256: converted.covered.sha256_hex(),
        native_prefix: prefix_len.map(|len| NativePrefix {
            len,
            sha256: converted.covered.prefix_sha256_hex(len),
        }),
        prefix_stable: converted.prefix_stable,
    }
}

/// What [`upload_frames`] did.
struct Uploaded {
    frames: u64,
    bytes: u64,
    /// The server's high-water mark after the appends.
    acknowledged_seq: u64,
    finalized: bool,
}

/// Whether an upload the registration answered with `action` ends with its
/// finalize (Fleet-Session-Archive.md §3 "Bulk import" step 5): always but
/// after a growth whose finalize the caller defers.
fn finalizes(action: SessionImportAction, defer_growth_finalize: bool) -> bool {
    match action {
        SessionImportAction::Append | SessionImportAction::Unchanged => !defer_growth_finalize,
        // `verify` is registered again before any upload; were it to reach
        // here, finalizing is the behaviour that never strands a recording.
        SessionImportAction::Created
        | SessionImportAction::Reimport
        | SessionImportAction::Verify => true,
    }
}

/// Upload the frames past the registration's high-water mark and finalize,
/// unless [`finalizes`] says the finalize waits.
async fn upload_frames(
    client: &RestClient,
    converted: &ConvertedSession,
    options: &UploadOptions<'_>,
    registration: &SessionImportResponse,
) -> Result<Uploaded, Interrupted> {
    let session_id = &registration.session_id;
    let generation = registration.recording_generation;
    let mut acknowledged = registration.acknowledged_seq;
    let pending: Vec<&ImportFrame> = converted
        .frames
        .iter()
        .filter(|frame| u64::from(frame.seq) > acknowledged)
        .collect();
    let mut frames_uploaded = 0u64;
    let mut bytes_uploaded = 0u64;
    for batch in batches(&pending) {
        let Some(last) = batch.last() else { continue };
        let mut body = Vec::new();
        for frame in batch {
            encode_frame(&frame.to_record(), &mut body).map_err(Interrupted::Failed)?;
        }
        if body.len() > RECORDING_APPEND_MAX_BODY_BYTES {
            // A conversion bounds its frames well below this; a frame that
            // still exceeds it would only be refused with `413`.
            return Err(Interrupted::Failed(UploadError::Other(anyhow::anyhow!(
                "frame {} is {} bytes, over the {RECORDING_APPEND_MAX_BODY_BYTES}-byte bound of \
                 a recording append",
                last.seq,
                body.len()
            ))));
        }
        if let Some(limiter) = options.limiter {
            limiter.acquire(body.len() as u64).await;
        }
        let body_len = body.len() as u64;
        let request = RecordingAppendRequest {
            frames: body,
            last_event_seq: u64::from(last.seq),
        };
        match client.imported_recording_append(session_id, &request, generation).await {
            Ok(response) => {
                acknowledged = acknowledged.max(response.acknowledged_seq);
                frames_uploaded += batch.len() as u64;
                bytes_uploaded += body_len;
                options.hooks.appended(session_id, acknowledged).await;
            }
            Err(error) => return Err(interrupted("append", error)),
        }
    }
    let finalized = finalizes(registration.action, options.defer_growth_finalize);
    if finalized {
        let finalize = RecordingFinalizeRequest {
            final_event_seq: acknowledged,
        };
        client
            .imported_recording_finalize(session_id, &finalize, generation)
            .await
            .map_err(|error| interrupted("finalize", error))?;
    }
    Ok(Uploaded {
        frames: frames_uploaded,
        bytes: bytes_uploaded,
        acknowledged_seq: acknowledged,
        finalized,
    })
}

/// `frames` in appends of at most [`MAX_APPEND_FRAMES`] frames and
/// [`MAX_APPEND_BYTES`] payload bytes (a larger frame alone).
fn batches<'f>(frames: &'f [&'f ImportFrame]) -> Vec<&'f [&'f ImportFrame]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut bytes = 0usize;
    for (index, frame) in frames.iter().enumerate() {
        let size = frame.payload.len() + 64;
        let full = index - start >= MAX_APPEND_FRAMES || (bytes + size > MAX_APPEND_BYTES);
        if index > start && full {
            out.push(&frames[start..index]);
            start = index;
            bytes = 0;
        }
        bytes += size;
    }
    if start < frames.len() {
        out.push(&frames[start..]);
    }
    out
}

/// Append `record` to `body` as one length-prefixed frame (`u32` little-endian
/// length, then the record).
fn encode_frame(record: &Record, body: &mut Vec<u8>) -> Result<(), UploadError> {
    let mut bytes = Vec::new();
    record
        .write_to(&mut bytes)
        .map_err(|error| UploadError::Other(anyhow::anyhow!("encoding a frame: {error}")))?;
    let len = u32::try_from(bytes.len())
        .map_err(|_| UploadError::Other(anyhow::anyhow!("a frame is larger than 4 GiB")))?;
    body.extend_from_slice(&len.to_le_bytes());
    body.extend_from_slice(&bytes);
    Ok(())
}

/// A failed client call as an [`UploadError`].
fn refused(what: &'static str, error: RestClientError) -> UploadError {
    match error {
        RestClientError::ServerError { status, details } => UploadError::Refused {
            what,
            status,
            detail: details.detail,
        },
        other => UploadError::Other(anyhow::Error::new(other).context(format!("the {what}"))),
    }
}

/// A failed append or finalize: superseded by a later registration when the
/// server names another recording generation (§3 "Recording generation").
fn interrupted(what: &'static str, error: RestClientError) -> Interrupted {
    let error = refused(what, error);
    if let UploadError::Refused {
        status: StatusCode::CONFLICT,
        detail,
        ..
    } = &error
    {
        let names_generation = serde_json::from_str::<serde_json::Value>(detail)
            .ok()
            .is_some_and(|body| body.get("recording_generation").is_some());
        if names_generation {
            return Interrupted::StaleGeneration;
        }
    }
    Interrupted::Failed(error)
}

/// Whether a registration's `409` is a lost compare-and-set (register again)
/// rather than the refusal of an older converter, which names the stored
/// `converter_version` and is final.
fn is_lost_race(error: &UploadError) -> bool {
    let UploadError::Refused {
        status: StatusCode::CONFLICT,
        detail,
        ..
    } = error
    else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(detail)
        .ok()
        .is_none_or(|body| body.get("received_converter_version").is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u32, payload_len: usize) -> ImportFrame {
        ImportFrame {
            seq,
            timestamp_ns: 0,
            kind_tag: 0,
            payload: vec![b'x'; payload_len],
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn batches_respect_both_limits_and_keep_a_large_frame_alone() {
        let frames: Vec<ImportFrame> = (1..=600).map(|seq| frame(seq, 10)).collect();
        let refs: Vec<&ImportFrame> = frames.iter().collect();
        let sizes: Vec<usize> = batches(&refs).iter().map(|batch| batch.len()).collect();
        assert_eq!(sizes, [256, 256, 88]);

        let frames = [frame(1, 10), frame(2, 2 * MAX_APPEND_BYTES), frame(3, 10)];
        let refs: Vec<&ImportFrame> = frames.iter().collect();
        let sizes: Vec<usize> = batches(&refs).iter().map(|batch| batch.len()).collect();
        assert_eq!(sizes, [1, 1, 1]);
        assert!(batches(&[]).is_empty());
    }

    /// Only a growth's finalize waits, and only when the caller defers it.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_deferred_growth_skips_the_finalize() {
        use SessionImportAction::{Append, Created, Reimport, Unchanged, Verify};
        for action in [Created, Reimport, Verify] {
            assert!(finalizes(action, true), "{action:?}");
            assert!(finalizes(action, false), "{action:?}");
        }
        for action in [Append, Unchanged] {
            assert!(!finalizes(action, true), "{action:?}");
            assert!(finalizes(action, false), "{action:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn conflicts_are_told_apart_by_their_bodies() {
        let conflict = |detail: &str| UploadError::Refused {
            what: "registration",
            status: StatusCode::CONFLICT,
            detail: detail.to_string(),
        };
        assert!(is_lost_race(&conflict("a concurrent registration won")));
        assert!(!is_lost_race(&conflict(
            r#"{"error":"older","converter_version":2,"received_converter_version":1}"#
        )));
        assert!(!is_lost_race(&UploadError::Refused {
            what: "registration",
            status: StatusCode::FORBIDDEN,
            detail: String::new(),
        }));
    }
}

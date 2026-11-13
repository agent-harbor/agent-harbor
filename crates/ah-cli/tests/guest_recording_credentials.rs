// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-1: a session's guest uploads its recording directly to the hub
//! with the token its bundle carries, and a token the hub refuses as expired
//! is replaced by the next one the host pushes — never by asking anyone
//! (`specs/Executor-Enrollment.md` §3.1.1, D7).

#[path = "common/failure_log.rs"]
mod failure_log;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::server::recording_credentials::{
    BundleRecordingCredentials, BundleRecordingSource, RecordingCredentialSource,
};
use ah_executor_control_proto::guest::GuestRecordingToken;
use ah_server::uploader::{AhrUploader, EncodedFrame};
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use failure_log::FailureLog;

const SESSION: &str = "guest-recording-session";
const EXPIRED: &str = "expired-recording-token";
const FRESH: &str = "fresh-recording-token";

/// A hub that accepts only the fresh token and records every credential it
/// was shown.
async fn start_hub(seen: Arc<Mutex<Vec<String>>>) -> String {
    let app = Router::new().route(
        "/api/v1/sessions/:id/recording/append",
        post(move |Path(id): Path<String>, headers: HeaderMap| {
            let seen = seen.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                seen.lock().unwrap().push(format!("{id} {auth}"));
                if auth != format!("AhRecordingToken {FRESH}") {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                let last = headers
                    .get("x-ah-last-event-seq")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0);
                Ok(Json(serde_json::json!({ "acknowledged_seq": last })))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind hub");
    let addr = listener.local_addr().expect("hub addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_recording_upload_resumes_after_a_pushed_token_refresh() {
    let mut log = FailureLog::new("guest-sessions", "recording-refresh");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let hub = start_hub(seen.clone()).await;
    let recordings = tempfile::tempdir().expect("recordings dir");

    // The bundle's token has expired by the time the first frame goes out.
    let bundle = BundleRecordingCredentials::with_renewal_wait(
        SESSION,
        Some(GuestRecordingToken {
            token: EXPIRED.to_string(),
            expires_at: Some(0),
        }),
        Duration::from_secs(30),
    );
    let source = BundleRecordingSource(bundle.clone());
    let credential = source.for_session(SESSION);
    let initial = credential.initial().await;
    let renewal: Arc<dyn ah_rest_client::CredentialRenewal> = credential;
    let uploader =
        AhrUploader::new_with_renewal(&hub, recordings.path().to_path_buf(), initial, renewal)
            .expect("uploader")
            .with_batch_params(1, Duration::from_millis(20));

    uploader.enqueue(
        SESSION,
        EncodedFrame {
            seq: 1,
            record_bytes: vec![1, 2, 3, 4],
        },
    );
    // The host pushes the next token a moment after the hub refused the
    // expired one; the renewal is waiting for it.
    let pusher = {
        let bundle = bundle.clone();
        let seen = seen.clone();
        tokio::spawn(async move {
            for _ in 0..200 {
                if !seen.lock().unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            bundle.refresh(GuestRecordingToken {
                token: FRESH.to_string(),
                expires_at: Some(i64::MAX),
            });
        })
    };
    let acknowledged = uploader
        .flush_and_block_until_acked(SESSION, Some(1), Duration::from_secs(20))
        .await;
    pusher.await.expect("pusher");
    let seen = seen.lock().unwrap().clone();
    log.note(&format!("acknowledged={acknowledged:?}\nseen={seen:#?}"));
    assert_eq!(acknowledged.ok(), Some(1), "log: {}", log.path().display());
    assert!(
        seen.first().is_some_and(|first| first.ends_with(EXPIRED)),
        "the expired bundle token is presented first; log: {}",
        log.path().display()
    );
    assert!(
        seen.last().is_some_and(|last| last.ends_with(FRESH)),
        "the upload resumes with the pushed token; log: {}",
        log.path().display()
    );
    assert_eq!(bundle.expires_at(), Some(i64::MAX));

    // A session the bundle is not for has no credential at all.
    let other = source.for_session("another-session");
    assert!(other.initial().await.is_none());
}

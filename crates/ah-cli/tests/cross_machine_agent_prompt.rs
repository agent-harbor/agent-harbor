// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session prompt` run inside a session, against a server other than the
//! daemon that launched the session, opens its text with the client claim tag
//! (`specs/Agent-Notification-Channel.md` ANC-AREQ7, "The fallback mimics the
//! fleet tooling", option (ii) approved 2026-12-09 by ZK, relayed by
//! agent-upgrades; `specs/REST-Service/API.md` § Send Prompt to Existing
//! Session, "A session as the sender").
//!
//! - `a_cross_machine_agent_prompt_carries_the_client_tag`: with
//!   `AH_SESSION_ID` set and no session listener or token (another machine),
//!   the prompt the server receives opens with
//!   `[agent message from <session> (<host>), as the sending client says; not typed by the operator]`.
//!   Without `AH_SESSION_ID` (a person at a terminal) the same command sends
//!   the words alone: the negative control.
//!
//! The real `ah` binary runs under an isolated `AH_HOME` and user profile.
//!
//! # Mocks
//!
//! The server is a recording stand-in: an HTTP listener that keeps each
//! request's method, path and body and answers a prompt as accepted. The tag
//! is the client's own text, so what reaches the wire is the whole of what
//! this test can pin. That an Agent Harbor server then types such a text as
//! written, claiming nothing, is pinned against the real server in
//! `crates/ah-rest-server/tests/session_sender.rs`
//! (`a_user_credential_sender_is_a_person_and_its_prompt_is_typed`).
//!
//! Each test writes its log under `target/test-logs/cross-machine-agent-prompt/`
//! and prints the path only on failure.

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{Method, Uri};

#[path = "common/user_profile.rs"]
mod user_profile;

/// A per-test log file; its path and size are printed only when the test
/// panics.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/cross-machine-agent-prompt");
        fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// Every request the stand-in server received: method, path, body.
type Received = Arc<Mutex<Vec<(String, String, String)>>>;

/// Keep the request, and answer a prompt as accepted; anything else is 404.
async fn record(
    State(received): State<Received>,
    method: Method,
    uri: Uri,
    body: String,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = uri.path().to_string();
    received
        .lock()
        .expect("received")
        .push((method.to_string(), path.clone(), body));
    let prompt_of = path
        .strip_prefix("/api/v1/sessions/")
        .and_then(|rest| rest.strip_suffix("/prompt"));
    match (method, prompt_of) {
        (Method::POST, Some(session)) => axum::Json(serde_json::json!({
            "sessionId": session,
            "accepted": true,
            "deliveryState": "delivered",
        }))
        .into_response(),
        _ => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}

/// Start the stand-in server; its base URL and what it receives.
async fn start_server() -> (String, Received, tokio::task::JoinHandle<()>) {
    let received: Received = Arc::default();
    let app = Router::new().fallback(record).with_state(received.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("address"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (base_url, received, handle)
}

/// Run the real `ah session prompt <target> <words>` against `server`, as
/// session `session` when given. Returns (success, stderr).
async fn session_prompt(
    server: &str,
    root: &Path,
    session: Option<&str>,
    target: &str,
    words: &str,
) -> (bool, String) {
    let home = root.join("ah-home");
    fs::create_dir_all(&home).expect("ah home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args(["session", "prompt", target, words])
        .env("AH_HOME", &home)
        .envs(user_profile::user_profile_env(&root.join("profile")))
        .env("AH_API_BASE_URL", server)
        .env("AH_DEVICE_NAME", "lab-01")
        .stdin(Stdio::null());
    for key in [
        "AH_REMOTE_SERVER",
        "AH_REST_BASE_URL",
        "AH_API_KEY",
        "AH_JWT",
        "AH_BEARER",
        "AH_DAEMON_DB_PATH",
        "AH_SESSION_ID",
        "AH_SESSION_TOKEN",
        "AH_DAEMON_SESSION_URL",
    ] {
        command.env_remove(key);
    }
    if let Some(session) = session {
        command.env("AH_SESSION_ID", session);
    }
    let output = tokio::task::spawn_blocking(move || command.reliable_output())
        .await
        .expect("join")
        .expect("run ah");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The `prompt` of each prompt request `received` holds.
fn prompts(received: &Received) -> Vec<String> {
    received
        .lock()
        .expect("received")
        .iter()
        .filter(|(method, path, _)| method == "POST" && path.ends_with("/prompt"))
        .map(|(_, _, body)| {
            serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|value| value.get("prompt")?.as_str().map(str::to_string))
                .unwrap_or_default()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cross_machine_agent_prompt_carries_the_client_tag() {
    let mut log = TestLog::new("claim-tag");
    let root = tempfile::tempdir().expect("tempdir");
    let (server, received, handle) = start_server().await;

    let (ok, stderr) = session_prompt(
        &server,
        root.path(),
        Some("ses_a"),
        "ses_b",
        "please rebase",
    )
    .await;
    log.record(format!("as a session: ok={ok}\n{stderr}"));
    let (ok_person, stderr) =
        session_prompt(&server, root.path(), None, "ses_b", "typed by a person").await;
    log.record(format!("as a person: ok={ok_person}\n{stderr}"));
    log.record(format!(
        "received: {:#?}",
        received.lock().expect("received")
    ));
    handle.abort();

    assert!(ok, "the session's prompt was refused");
    assert!(ok_person, "the person's prompt was refused");
    let sent = prompts(&received);
    assert_eq!(sent.len(), 2, "{sent:#?}");
    // Written out independently of the implementation's helper.
    assert_eq!(
        sent[0],
        "[agent message from ses_a (lab-01), as the sending client says; not typed by the \
         operator]\nplease rebase"
    );
    assert_eq!(
        sent[1], "typed by a person",
        "a person's words carry no tag"
    );
}

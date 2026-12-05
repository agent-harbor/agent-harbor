// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An operator-trusted front-end decides approval requests itself
//! (`specs/Interactive-Login-Requests.md` APR-AREQ12, proposed 2026-12-02;
//! OPERATOR DIRECTION 2026-12-01, Note 769).
//!
//! A front-end the person enrolled (with the APR-AREQ6 confirmation) holds a
//! decision key in its platform's key store. To decide, it asks for a
//! decision challenge bound to the request and the decision, has the
//! platform sign it after the platform's own confirmation, and sends the
//! signature with the decision (in the `Ah-Front-End`, `Ah-Decision-Challenge`
//! and `Ah-Decision-Signature` headers). The server decides only on a valid signature
//! of an enrolled, unrevoked front-end over a fresh challenge for this
//! request and this decision.
//!
//! The platform key is a software P-256 key here: the server sees only its
//! public half and its signatures, as it does of a Secure Enclave, Windows
//! Hello or TPM key.
//!
//! Run: `cargo nextest run -p ah-rest-server --test approval_front_end_decision`
//!
//! @tag approval-requests

#![allow(clippy::disallowed_methods)]
// tests write diagnostics to their logs
#![cfg(unix)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    ApprovalRequest, ApprovalStep, ApprovalStepKind, CreateApprovalRequest, CreateTaskRequest,
    LoginStatus,
};
use ah_rest_server::data_auth::{UiAuth, UiCredentialKind};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::{Server, ServerConfig};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use reqwest::StatusCode;
use serde_json::{Value, json};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;
#[path = "common/person_presence.rs"]
mod person_presence;
use person_presence::ScriptedPresence;

struct Daemon {
    base: String,
    ui_auth: Arc<UiAuth>,
    handle: tokio::task::JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn make_task_request() -> CreateTaskRequest {
    serde_json::from_value(json!({
        "prompt": "acquire servers",
        "repo": {"mode": "none"},
        "runtime": {"type": "local"},
        "agents": [{"type": "claude", "version": "latest", "model": "sonnet", "count": 1}],
        "output": {"format": "text", "flavor": "native"}
    }))
    .expect("a task request")
}

/// A single-user daemon with REST authentication off, whose operating-system
/// prompt is `presence`, and whose callers hold every approval category.
async fn start_daemon(presence: &Arc<ScriptedPresence>) -> Daemon {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.person_credentials = presence.credentials();
    state.grantee_resolver = Arc::new(StubGranteeResolver::with(
        WorkspaceRole::Operator,
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Operator,
            authenticated: true,
            bound_identity: true,
            grants: [RequestCategory::SpendApprove].into_iter().collect::<BTreeSet<_>>(),
            wildcard: false,
            spend_envelope: None,
        },
    ));
    state
        .session_store
        .create_session(&make_task_request())
        .await
        .expect("create session");
    let ui_auth = Arc::clone(&state.ui_auth);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = client().get(format!("{base}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the daemon did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Daemon {
        base,
        ui_auth,
        handle,
        _temp: temp,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

/// A front-end's decision key: a P-256 key whose public half the server
/// stores as an uncompressed SEC1 point (base64url).
struct DecisionKey(SigningKey);

impl DecisionKey {
    fn new(seed: u8) -> Self {
        Self(SigningKey::from_slice(&[seed; 32]).expect("a P-256 scalar"))
    }

    fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.verifying_key().to_encoded_point(false).as_bytes())
    }

    /// The platform's signature (ECDSA P-256, SHA-256, DER) over `message`,
    /// the base64url bytes the server gave with the challenge.
    fn sign(&self, message: &str) -> String {
        let bytes = URL_SAFE_NO_PAD.decode(message).expect("the bytes to sign");
        let signature: Signature = self.0.sign(&bytes);
        URL_SAFE_NO_PAD.encode(signature.to_der().as_bytes())
    }
}

impl Daemon {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn ui_token(&self) -> String {
        self.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint the UI token")
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = client().request(method, self.url(path));
        if let Some(body) = body {
            request = request.json(&body);
        }
        if let Some(token) = token {
            request = request.header("Authorization", format!("AhUiToken {token}"));
        }
        let response = request.send().await.expect("send");
        let status = response.status();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// Enrol `name` with `key`, as the person (a UI credential the operating
    /// system confirms) when `token` is given.
    async fn enrol(
        &self,
        name: &str,
        key: &DecisionKey,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        self.send(
            reqwest::Method::POST,
            "/api/v1/approval-front-ends",
            Some(json!({ "name": name, "publicKey": key.public_key() })),
            token,
        )
        .await
    }

    async fn raise(&self, summary: &str) -> ApprovalRequest {
        let body = CreateApprovalRequest {
            category: "spend.approve".into(),
            step: ApprovalStep {
                kind: ApprovalStepKind::Payment,
                summary: summary.into(),
                counterparty: Some("Example Hosting".into()),
                template: None,
                template_fields: None,
                rendered_from_template: false,
                text: None,
                details: vec![],
                site: None,
                amount_minor: Some(4_200),
                currency: Some("USD".into()),
            },
            evidence: vec![],
            expires_at: (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339(),
            session_id: None,
            task_id: None,
            surface: None,
        };
        let (status, body) = self
            .send(
                reqwest::Method::POST,
                "/api/v1/approval-requests",
                Some(serde_json::to_value(body).expect("json")),
                None,
            )
            .await;
        assert!(status.is_success(), "raise: {status} {body}");
        serde_json::from_value(body).expect("an approval request")
    }

    /// A decision challenge for `decision` on request `id`: the challenge and
    /// the base64url bytes the platform signs.
    async fn challenge(&self, id: &str, decision: &Value) -> (String, String) {
        let (status, body) = self
            .send(
                reqwest::Method::POST,
                &format!("/api/v1/approval-requests/{id}/decision-challenge"),
                Some(decision.clone()),
                None,
            )
            .await;
        assert!(status.is_success(), "challenge: {status} {body}");
        (
            body["challenge"].as_str().expect("challenge").to_string(),
            body["signedMessage"].as_str().expect("signedMessage").to_string(),
        )
    }

    /// Decide request `id` with `decision`, signed by `front_end` when given:
    /// its name, the challenge and the signature travel in the
    /// `Ah-Front-End`, `Ah-Decision-Challenge` and `Ah-Decision-Signature`
    /// headers beside the ordinary decision body.
    async fn decide(
        &self,
        id: &str,
        decision: &Value,
        front_end: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = client()
            .post(self.url(&format!("/api/v1/approval-requests/{id}/decision")))
            .json(decision);
        if let Some(front_end) = front_end {
            request = request
                .header("Ah-Front-End", front_end["name"].as_str().expect("name"))
                .header(
                    "Ah-Decision-Challenge",
                    front_end["challenge"].as_str().expect("challenge"),
                )
                .header(
                    "Ah-Decision-Signature",
                    front_end["signature"].as_str().expect("signature"),
                );
        }
        let response = request.send().await.expect("decide");
        let status = response.status();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn status_of(&self, id: &str) -> LoginStatus {
        let (_, body) = self
            .send(
                reqwest::Method::GET,
                &format!("/api/v1/approval-requests/{id}"),
                None,
                None,
            )
            .await;
        serde_json::from_value::<ApprovalRequest>(body)
            .expect("an approval request")
            .status
    }
}

fn signed(name: &str, challenge: &str, signature: &str) -> Value {
    json!({ "name": name, "challenge": challenge, "signature": signature })
}

/// An enrolled front-end decides a request with its platform's signature over
/// a fresh challenge, and the record names the front-end. Each of these is
/// refused with `403` and leaves the request pending: no signature, a
/// challenge of another request, a challenge of another decision, a used
/// challenge, a front-end that is not enrolled, a revoked front-end. Enrolling
/// itself needs the person credential (APR-AREQ6).
///
/// @tag approval-requests
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[tokio::test(flavor = "multi_thread")]
async fn an_enrolled_front_end_decides_with_its_platform_signature_and_nothing_else_does() {
    let mut log = FailureLog::new("approval_front_end_decision", "front_end_decides");
    let presence = ScriptedPresence::confirming();
    let daemon = start_daemon(&presence).await;
    let key = DecisionKey::new(7);
    let approve = json!({ "decision": "approve" });

    // Enrolling needs the person credential.
    let (status, body) = daemon.enrol("codetracer", &key, None).await;
    log.record(format_args!("enrol without the person: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let token = daemon.ui_token();
    let (status, body) = daemon.enrol("codetracer", &key, Some(&token)).await;
    log.record(format_args!("enrol: {status} {body}"));
    assert!(status.is_success(), "{body}");
    let (_, listed) = daemon
        .send(
            reqwest::Method::GET,
            "/api/v1/approval-front-ends",
            None,
            None,
        )
        .await;
    assert!(
        listed.to_string().contains("codetracer"),
        "the enrolled front-end is listed: {listed}"
    );

    let first = daemon.raise("Pay Example Hosting 42.00 USD").await;
    let second = daemon.raise("Pay Example Hosting 43.00 USD").await;
    let id = first.id.clone();

    // No signature: the person credential is still required.
    let (status, body) = daemon.decide(&id, &approve, None).await;
    log.record(format_args!("unsigned: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A challenge of another request.
    let (challenge, message) = daemon.challenge(&second.id, &approve).await;
    let (status, body) = daemon
        .decide(
            &id,
            &approve,
            Some(signed("codetracer", &challenge, &key.sign(&message))),
        )
        .await;
    log.record(format_args!("another request's challenge: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A challenge of another decision (a rejection signed, an approval sent).
    let reject = json!({ "decision": "reject", "reason": "too dear" });
    let (challenge, message) = daemon.challenge(&id, &reject).await;
    let (status, body) = daemon
        .decide(
            &id,
            &approve,
            Some(signed("codetracer", &challenge, &key.sign(&message))),
        )
        .await;
    log.record(format_args!(
        "another decision's challenge: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A front-end that is not enrolled, with a key of its own.
    let stranger = DecisionKey::new(9);
    let (challenge, message) = daemon.challenge(&id, &approve).await;
    let (status, body) = daemon
        .decide(
            &id,
            &approve,
            Some(signed("stranger", &challenge, &stranger.sign(&message))),
        )
        .await;
    log.record(format_args!("not enrolled: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // The enrolled name with a signature of another key.
    let (challenge, message) = daemon.challenge(&id, &approve).await;
    let (status, body) = daemon
        .decide(
            &id,
            &approve,
            Some(signed("codetracer", &challenge, &stranger.sign(&message))),
        )
        .await;
    log.record(format_args!("another key: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        daemon.status_of(&id).await,
        LoginStatus::Pending,
        "every refusal left it pending"
    );

    // The enrolled front-end's signature over a fresh challenge decides it.
    let (challenge, message) = daemon.challenge(&id, &approve).await;
    let signature = key.sign(&message);
    let (status, body) = daemon
        .decide(
            &id,
            &approve,
            Some(signed("codetracer", &challenge, &signature)),
        )
        .await;
    log.record(format_args!("signed: {status} {body}"));
    assert!(status.is_success(), "{body}");
    assert_ne!(daemon.status_of(&id).await, LoginStatus::Pending, "decided");
    assert!(
        body["audit"].to_string().contains("codetracer"),
        "the decision names the front-end: {body}"
    );

    // The same challenge again, on the other request after re-signing: used.
    let (status, body) = daemon
        .decide(
            &second.id,
            &approve,
            Some(signed("codetracer", &challenge, &signature)),
        )
        .await;
    log.record(format_args!("used challenge: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Revoked: its decisions are refused from then on.
    let (status, body) = daemon
        .send(
            reqwest::Method::DELETE,
            "/api/v1/approval-front-ends/codetracer",
            None,
            Some(&token),
        )
        .await;
    log.record(format_args!("revoke: {status} {body}"));
    assert!(status.is_success(), "{body}");
    let (challenge, message) = daemon.challenge(&second.id, &approve).await;
    let (status, body) = daemon
        .decide(
            &second.id,
            &approve,
            Some(signed("codetracer", &challenge, &key.sign(&message))),
        )
        .await;
    log.record(format_args!("revoked: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(daemon.status_of(&second.id).await, LoginStatus::Pending);
}

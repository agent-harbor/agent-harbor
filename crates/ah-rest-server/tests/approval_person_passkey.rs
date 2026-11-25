// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! On a hosted deployment only the person decides an approval request or
//! grants the payment capability, confirmed by a WebAuthn passkey assertion
//! with user verification bound to the request (APR-AREQ6 of
//! `specs/Interactive-Login-Requests.md`, the hosted passkey of 2026-11-17;
//! milestone AQ10 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! These run a real multi-tenant server on loopback with its hosted harness
//! (a person signs up and signs in for a browser session cookie), and call it
//! over HTTP: the real tenant middleware, handlers, store and the person
//! passkey routes. The passkey is a software authenticator in this file: a
//! P-256 key (RustCrypto `p256`) that builds the `none` attestation object of
//! a registration and signs real assertions over
//! `authenticatorData || SHA-256(clientDataJSON)`, with the User Verified
//! flag set or not. Nothing on the server side is mocked but the grantee
//! resolver (every caller holds the approval categories). Counterparties are
//! synthetic.
//!
//! @tag approval-requests
//! @tag integration
//! @spec specs/Interactive-Login-Requests.md

#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    ApprovalAuditEvent, ApprovalRequest, ApprovalStep, ApprovalStepKind, Capability,
    CapabilityLimits, CapabilityPolicyBody, CeilingEntry, CreateApprovalRequest,
    CreateCapabilityGrants, CreateTaskRequest, GrantSpec, LoginStatus, OutputConfig, RepoConfig,
    RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::config::{DeploymentMode, PlatformConfig};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::{Server, ServerConfig};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use p256::ecdsa::{Signature, SigningKey, signature::Signer as _};
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// The deployment's canonical origin: its host is the passkey RP ID.
const ORIGIN: &str = "https://app.example.test";
const RP_ID: &str = "app.example.test";

/// The authenticator data flags (<https://www.w3.org/TR/webauthn-3/#authdata-flags>).
const UP: u8 = 0x01;
const UV: u8 = 0x04;
const AT: u8 = 0x40;

// ---------------------------------------------------------------------------
// The software authenticator

/// A passkey held by a software authenticator: a P-256 key, its credential
/// id and its signature counter.
struct SoftPasskey {
    key: SigningKey,
    id: Vec<u8>,
    counter: u32,
}

impl SoftPasskey {
    fn new() -> Self {
        let mut id = vec![0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut id);
        Self {
            key: SigningKey::random(&mut rand::rngs::OsRng),
            id,
            counter: 0,
        }
    }

    fn id(&self) -> String {
        B64.encode(&self.id)
    }

    fn client_data(ceremony: &str, challenge: &str, origin: &str) -> Vec<u8> {
        json!({
            "type": ceremony,
            "challenge": challenge,
            "origin": origin,
            "crossOrigin": false,
        })
        .to_string()
        .into_bytes()
    }

    /// The `credential` of `navigator.credentials.create()` for `options`: a
    /// `none` attestation whose authenticator data carries the RP ID hash,
    /// UP | UV | AT, a zero counter, the credential id and the COSE key.
    fn register(&self, options: &Value) -> Value {
        use ciborium::value::{Integer, Value as Cbor};
        let challenge = options["publicKey"]["challenge"].as_str().expect("challenge");
        assert_eq!(options["publicKey"]["rp"]["id"], RP_ID);
        assert_eq!(
            options["publicKey"]["authenticatorSelection"]["userVerification"],
            "required"
        );
        let point = self.key.verifying_key().to_encoded_point(false);
        let cose = Cbor::Map(vec![
            (
                Cbor::Integer(Integer::from(1)),
                Cbor::Integer(Integer::from(2)),
            ),
            (
                Cbor::Integer(Integer::from(3)),
                Cbor::Integer(Integer::from(-7)),
            ),
            (
                Cbor::Integer(Integer::from(-1)),
                Cbor::Integer(Integer::from(1)),
            ),
            (
                Cbor::Integer(Integer::from(-2)),
                Cbor::Bytes(point.x().expect("x").to_vec()),
            ),
            (
                Cbor::Integer(Integer::from(-3)),
                Cbor::Bytes(point.y().expect("y").to_vec()),
            ),
        ]);
        let mut cose_bytes = Vec::new();
        ciborium::ser::into_writer(&cose, &mut cose_bytes).expect("COSE key");
        let mut auth_data = Sha256::digest(RP_ID.as_bytes()).to_vec();
        auth_data.push(UP | UV | AT);
        auth_data.extend_from_slice(&0u32.to_be_bytes());
        auth_data.extend_from_slice(&[0u8; 16]);
        auth_data.extend_from_slice(&(self.id.len() as u16).to_be_bytes());
        auth_data.extend_from_slice(&self.id);
        auth_data.extend_from_slice(&cose_bytes);
        let attestation = Cbor::Map(vec![
            (Cbor::Text("fmt".into()), Cbor::Text("none".into())),
            (Cbor::Text("attStmt".into()), Cbor::Map(vec![])),
            (Cbor::Text("authData".into()), Cbor::Bytes(auth_data)),
        ]);
        let mut attestation_bytes = Vec::new();
        ciborium::ser::into_writer(&attestation, &mut attestation_bytes).expect("attestation");
        json!({
            "nickname": "laptop",
            "credential": {
                "id": self.id(),
                "type": "public-key",
                "response": {
                    "clientDataJSON": B64.encode(Self::client_data("webauthn.create", challenge, ORIGIN)),
                    "attestationObject": B64.encode(&attestation_bytes),
                },
            },
        })
    }

    /// The `credential` of `navigator.credentials.get()` for `options`,
    /// signed with `flags` and the next counter value (or `counter`).
    fn assert_with(&mut self, options: &Value, flags: u8, counter: Option<u32>) -> Value {
        self.forge(
            options,
            Forge {
                flags,
                counter,
                ..Forge::default()
            },
        )
    }

    /// An assertion for `options` built as `forge` says: a genuine one with
    /// [`Forge::default`] and the next counter, or one that fails exactly one
    /// relying-party check.
    fn forge(&mut self, options: &Value, forge: Forge) -> Value {
        let challenge = match &forge.challenge {
            Some(challenge) => challenge.clone(),
            None => options["publicKey"]["challenge"].as_str().expect("challenge").to_string(),
        };
        assert_eq!(options["publicKey"]["rpId"], RP_ID);
        assert_eq!(options["publicKey"]["userVerification"], "required");
        let counter = forge.counter.unwrap_or_else(|| {
            self.counter += 1;
            self.counter
        });
        let mut auth_data = Sha256::digest(forge.rp_id.as_bytes()).to_vec();
        auth_data.push(forge.flags);
        auth_data.extend_from_slice(&counter.to_be_bytes());
        let mut client_data = Self::client_data(forge.ceremony, &challenge, forge.origin);
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data));
        let signature: Signature = forge.key.as_ref().unwrap_or(&self.key).sign(&signed);
        match forge.tamper {
            Tamper::Nothing => {}
            // The counter's low byte: the RP ID hash and the flags still pass,
            // so only the signature can catch it.
            Tamper::AuthenticatorData => auth_data[36] ^= 0x01,
            // Still valid JSON with the same type, challenge and origin.
            Tamper::ClientData => {
                let mut value: Value = serde_json::from_slice(&client_data).expect("JSON");
                value["crossOrigin"] = json!(true);
                client_data = value.to_string().into_bytes();
            }
        }
        json!({
            "credential": {
                "id": self.id(),
                "type": "public-key",
                "response": {
                    "clientDataJSON": B64.encode(&client_data),
                    "authenticatorData": B64.encode(&auth_data),
                    "signature": B64.encode(signature.to_der().as_bytes()),
                },
            },
        })
    }

    /// A user-verified assertion with the next counter.
    fn assert(&mut self, options: &Value) -> Value {
        self.assert_with(options, UP | UV, None)
    }
}

/// How [`SoftPasskey::forge`] builds an assertion. The default is what a
/// genuine authenticator sends for the options: this RP ID and origin,
/// `webauthn.get`, UP | UV, the next counter, the passkey's own key and the
/// options' challenge, untouched after signing.
struct Forge {
    flags: u8,
    counter: Option<u32>,
    rp_id: &'static str,
    ceremony: &'static str,
    origin: &'static str,
    /// Sign with this key instead of the registered one.
    key: Option<SigningKey>,
    /// Answer this challenge (base64url) instead of the options' one.
    challenge: Option<String>,
    tamper: Tamper,
}

impl Default for Forge {
    fn default() -> Self {
        Self {
            flags: UP | UV,
            counter: None,
            rp_id: RP_ID,
            ceremony: "webauthn.get",
            origin: ORIGIN,
            key: None,
            challenge: None,
            tamper: Tamper::Nothing,
        }
    }
}

/// A byte changed after the authenticator signed.
enum Tamper {
    Nothing,
    AuthenticatorData,
    ClientData,
}

// ---------------------------------------------------------------------------
// Harness

struct Hosted {
    base: String,
    session_id: String,
    sdk_token_for: Box<dyn Fn(&str) -> String + Send + Sync>,
    handle: tokio::task::JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for Hosted {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// A browser session of the hosted harness: its cookies and CSRF token.
#[derive(Clone)]
struct Browser {
    cookie: String,
    csrf: String,
    org: String,
}

fn make_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "acquire servers".into(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        allowed_tools: None,
    }
}

/// A multi-tenant server with the hosted harness's sign-in, whose canonical
/// origin is `origin`, and whose callers hold every approval category.
async fn start_hosted(origin: &str) -> Hosted {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(format!("passkey-secret-{}", uuid::Uuid::new_v4().simple())),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: true,
            billing_service_url: None,
            canonical_origin: Some(origin.to_string()),
            ..Default::default()
        },
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.grantee_resolver = Arc::new(StubGranteeResolver::with(
        WorkspaceRole::Operator,
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Operator,
            authenticated: true,
            bound_identity: true,
            grants: [
                RequestCategory::OrgChange,
                RequestCategory::PublicationApprove,
                RequestCategory::SpendApprove,
            ]
            .into_iter()
            .collect::<BTreeSet<_>>(),
            wildcard: false,
            spend_envelope: None,
        },
    ));
    let session_id = state
        .session_store
        .create_session(&make_task_request())
        .await
        .expect("create session")
        .pop()
        .expect("session id");
    let sdk_tokens = state.sdk_tokens.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(format!("{base}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not start"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Hosted {
        base,
        session_id,
        sdk_token_for: Box::new(move |org: &str| {
            sdk_tokens
                .mint_manager_token_for_tenant("passkey-task", Some(org))
                .expect("mint an SDK token")
        }),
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

/// `name=value` of the `Set-Cookie` header named `name`.
fn cookie_pair(response: &reqwest::Response, name: &str) -> String {
    response
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
        .and_then(|value| value.split(';').next())
        .unwrap_or_else(|| panic!("a {name} cookie"))
        .to_string()
}

impl Hosted {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Sign up a person (their own organization) and sign them in.
    async fn sign_up(&self) -> (String, String) {
        let email = format!("person-{}@example.test", uuid::Uuid::new_v4().simple());
        let password = "CorrectHorseBatteryStaple1!";
        let response = client()
            .post(self.url("/api/v1/auth/signup"))
            .json(&json!({ "email": email, "password": password, "name": "A Person" }))
            .send()
            .await
            .expect("signup");
        assert_eq!(response.status(), StatusCode::CREATED, "signup");
        (email, password.to_string())
    }

    /// A browser session of `email`.
    async fn sign_in(&self, (email, password): &(String, String)) -> Browser {
        let response = client()
            .post(self.url("/api/v1/auth/signin"))
            .json(&json!({ "email": email, "password": password }))
            .send()
            .await
            .expect("signin");
        assert_eq!(response.status(), StatusCode::OK, "signin");
        let cookie = format!(
            "{}; {}",
            cookie_pair(&response, "__Host-ah_hosted_session"),
            cookie_pair(&response, "__Host-ah_csrf")
        );
        let body: Value = response.json().await.expect("signin body");
        Browser {
            cookie,
            csrf: body["csrfToken"].as_str().expect("csrfToken").to_string(),
            org: body["tenantId"].as_str().expect("tenantId").to_string(),
        }
    }

    /// `method path` with `browser`'s session (and its CSRF token).
    async fn call(
        &self,
        browser: &Browser,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> (StatusCode, Value) {
        let mut request = client()
            .request(method, self.url(path))
            .header(reqwest::header::COOKIE, &browser.cookie)
            .header("x-csrf-token", &browser.csrf);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.expect("call");
        let status = response.status();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn post(&self, browser: &Browser, path: &str, body: &Value) -> (StatusCode, Value) {
        self.call(browser, reqwest::Method::POST, path, Some(body)).await
    }

    /// `POST path` with an agent's SDK token for `org`.
    async fn post_as_agent(&self, org: &str, path: &str, body: &Value) -> (StatusCode, Value) {
        let response = client()
            .post(self.url(path))
            .header(
                "Authorization",
                format!("AhSdkToken {}", (self.sdk_token_for)(org)),
            )
            .json(body)
            .send()
            .await
            .expect("agent call");
        let status = response.status();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// Raise a payment approval request as `browser`'s person.
    async fn raise(&self, browser: &Browser) -> ApprovalRequest {
        let body = CreateApprovalRequest {
            category: "spend.approve".into(),
            step: ApprovalStep {
                kind: ApprovalStepKind::Payment,
                summary: "Pay Example Hosting 42.00 USD".into(),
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
            .post(
                browser,
                "/api/v1/approval-requests",
                &serde_json::to_value(&body).unwrap(),
            )
            .await;
        assert!(status.is_success(), "raise: {status} {body}");
        serde_json::from_value(body).expect("an approval request")
    }

    async fn request(&self, browser: &Browser, id: &str) -> ApprovalRequest {
        let (status, body) = self
            .call(
                browser,
                reqwest::Method::GET,
                &format!("/api/v1/approval-requests/{id}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value(body).expect("an approval request")
    }

    async fn approve(&self, browser: &Browser, id: &str) -> (StatusCode, Value) {
        self.post(
            browser,
            &format!("/api/v1/approval-requests/{id}/decision"),
            &json!({ "decision": "approve" }),
        )
        .await
    }

    /// Register `passkey` for `browser`'s person.
    async fn register(&self, browser: &Browser, passkey: &SoftPasskey) -> (StatusCode, Value) {
        let (status, options) = self
            .post(
                browser,
                "/api/v1/person-passkeys/registration/options",
                &json!({}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "registration options: {options}");
        self.post(
            browser,
            "/api/v1/person-passkeys/registration",
            &passkey.register(&options),
        )
        .await
    }

    async fn assertion_options(&self, browser: &Browser, body: &Value) -> (StatusCode, Value) {
        self.post(browser, "/api/v1/person-passkeys/assertion/options", body).await
    }

    async fn assertion(&self, browser: &Browser, credential: &Value) -> (StatusCode, Value) {
        self.post(browser, "/api/v1/person-passkeys/assertion", credential).await
    }

    /// A user-verified assertion for `request_id` with `passkey`.
    async fn confirm_request(
        &self,
        browser: &Browser,
        passkey: &mut SoftPasskey,
        request_id: &str,
    ) -> (StatusCode, Value) {
        let (status, options) = self
            .assertion_options(
                browser,
                &json!({ "purpose": "approval_request", "requestId": request_id }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{options}");
        self.assertion(browser, &passkey.assert(&options)).await
    }
}

fn refusals(request: &ApprovalRequest) -> Vec<String> {
    request
        .audit
        .iter()
        .filter(|entry| entry.event == ApprovalAuditEvent::Refused)
        .map(|entry| entry.detail.clone().unwrap_or_default())
        .collect()
}

fn text(body: &Value) -> String {
    body.to_string()
}

// ---------------------------------------------------------------------------
// The decision route

#[test]
fn hosted_decision_requires_passkey_with_user_verification() {
    on_entrypoint_stack(hosted_decision_requires_passkey_with_user_verification_body);
}

async fn hosted_decision_requires_passkey_with_user_verification_body() {
    let mut log = FailureLog::new(
        "approval-person-passkey",
        "hosted-decision-requires-passkey-with-user-verification",
    );
    let hosted = start_hosted(ORIGIN).await;
    let account = hosted.sign_up().await;
    let browser = hosted.sign_in(&account).await;
    let request = hosted.raise(&browser).await;
    let other = hosted.raise(&browser).await;
    let id = request.id.clone();

    // No passkey assertion: refused, audited, still pending.
    let (status, body) = hosted.approve(&browser, &id).await;
    log.record(format_args!("no assertion: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(text(&body).contains("APR-AREQ6"), "{body}");
    let after = hosted.request(&browser, &id).await;
    assert_eq!(after.status, LoginStatus::Pending);
    assert!(
        refusals(&after).iter().any(|r| r.contains("APR-AREQ6")),
        "the refusal is audited: {:?}",
        after.audit
    );

    // An agent can neither register a passkey nor ask for an assertion.
    let (status, body) = hosted
        .post_as_agent(
            &browser.org,
            "/api/v1/person-passkeys/registration/options",
            &json!({}),
        )
        .await;
    log.record(format_args!("agent registration options: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = hosted
        .post_as_agent(
            &browser.org,
            "/api/v1/person-passkeys/assertion/options",
            &json!({ "purpose": "approval_request", "requestId": id }),
        )
        .await;
    log.record(format_args!("agent assertion options: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Before a passkey is registered there is nothing to assert with.
    let (status, body) = hosted
        .assertion_options(
            &browser,
            &json!({ "purpose": "approval_request", "requestId": id }),
        )
        .await;
    log.record(format_args!("options without a passkey: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(text(&body).contains("no registered passkey"), "{body}");

    // The person registers a passkey from their browser session.
    let mut passkey = SoftPasskey::new();
    let (status, body) = hosted.register(&browser, &passkey).await;
    log.record(format_args!("registration: {status} {body}"));
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["credentialId"], passkey.id());

    // An assertion without the User Verified flag: refused and audited on the
    // request; the decision is still refused.
    let (status, options) = hosted
        .assertion_options(
            &browser,
            &json!({ "purpose": "approval_request", "requestId": id }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{options}");
    let challenge = B64
        .decode(options["publicKey"]["challenge"].as_str().unwrap())
        .expect("a base64url challenge");
    assert!(
        challenge
            .windows(id.len() + 2)
            .any(|window| window == format!("\0{id}\0").as_bytes()),
        "the challenge carries the request id"
    );
    let (status, body) = hosted.assertion(&browser, &passkey.assert_with(&options, UP, None)).await;
    log.record(format_args!("assertion without UV: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(text(&body).contains("APR-AREQ6"), "{body}");
    let after = hosted.request(&browser, &id).await;
    assert!(
        refusals(&after).iter().any(|r| r.contains("did not verify the user")),
        "the UV refusal is audited on the request: {:?}",
        after.audit
    );
    let (status, body) = hosted.approve(&browser, &id).await;
    log.record(format_args!(
        "decision after a non-UV assertion: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A user-verified assertion bound to another request: accepted for that
    // request, and the decision of this one is still refused and audited.
    let (status, body) = hosted.confirm_request(&browser, &mut passkey, &other.id).await;
    log.record(format_args!(
        "assertion for another request: {status} {body}"
    ));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["requestId"], other.id.as_str());
    let refused_before = refusals(&hosted.request(&browser, &id).await).len();
    let (status, body) = hosted.approve(&browser, &id).await;
    log.record(format_args!(
        "decision with another request's assertion: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(text(&body).contains("APR-AREQ6"), "{body}");
    let after = hosted.request(&browser, &id).await;
    assert_eq!(after.status, LoginStatus::Pending);
    assert_eq!(refusals(&after).len(), refused_before + 1, "audited");

    // The challenge is single use: the same signed assertion again is refused.
    let (status, options) = hosted
        .assertion_options(
            &browser,
            &json!({ "purpose": "approval_request", "requestId": id }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let signed = passkey.assert(&options);
    let replayed = signed.clone();
    let (status, body) = hosted.assertion(&browser, &signed).await;
    log.record(format_args!(
        "UV assertion for this request: {status} {body}"
    ));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["purpose"], "approval_request");
    let (status, body) = hosted.assertion(&browser, &replayed).await;
    log.record(format_args!("replayed assertion: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // The confirmation is bound to the credential it was given with: another
    // browser session of the same person is refused.
    let second = hosted.sign_in(&account).await;
    let (status, body) = hosted.approve(&second, &id).await;
    log.record(format_args!(
        "decision from another session: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // With the user-verified assertion bound to this request, it is decided.
    let (status, body) = hosted.approve(&browser, &id).await;
    log.record(format_args!("decision with the passkey: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    let decided = hosted.request(&browser, &id).await;
    assert_eq!(decided.status, LoginStatus::Completed);
    assert_eq!(
        decided.audit.iter().filter(|e| e.event == ApprovalAuditEvent::Approved).count(),
        1
    );

    // A counter that does not increase (a cloned authenticator) is refused
    // and disables the passkey.
    let third = hosted.raise(&browser).await;
    let (status, options) = hosted
        .assertion_options(
            &browser,
            &json!({ "purpose": "approval_request", "requestId": third.id }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let stale = passkey.counter;
    let (status, body) = hosted
        .assertion(
            &browser,
            &passkey.assert_with(&options, UP | UV, Some(stale)),
        )
        .await;
    log.record(format_args!("counter not increased: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = hosted
        .assertion_options(
            &browser,
            &json!({ "purpose": "approval_request", "requestId": third.id }),
        )
        .await;
    log.record(format_args!(
        "options after the counter regressed: {status} {body}"
    ));
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the passkey is disabled: {body}"
    );
}

// ---------------------------------------------------------------------------
// Each relying-party check of the hosted assertion

impl Hosted {
    /// Fresh assertion options for `request_id`.
    async fn request_options(&self, browser: &Browser, request_id: &str) -> Value {
        let (status, options) = self
            .assertion_options(
                browser,
                &json!({ "purpose": "approval_request", "requestId": request_id }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{options}");
        options
    }
}

/// Every check the hosted assertion relies on refuses an assertion that fails
/// it alone: the RP ID hash, UP and UV each, the challenge (never issued,
/// issued to another session, already consumed), the origin, the ceremony
/// type, the signature (another key, a byte of the authenticator data or of
/// `clientDataJSON` changed after signing) and the counter (equal non-zero
/// and lower are refused, 0 after 0 is not). None of the failed ones
/// confirms the person, and none but the counter disables the passkey: a
/// genuine assertion afterwards still decides the request.
#[test]
fn hosted_assertion_refuses_each_failed_relying_party_check() {
    on_entrypoint_stack(hosted_assertion_refuses_each_failed_relying_party_check_body);
}

async fn hosted_assertion_refuses_each_failed_relying_party_check_body() {
    let mut log = FailureLog::new(
        "approval-person-passkey",
        "hosted-assertion-refuses-each-failed-relying-party-check",
    );
    let hosted = start_hosted(ORIGIN).await;
    let account = hosted.sign_up().await;
    let browser = hosted.sign_in(&account).await;
    let request = hosted.raise(&browser).await;
    let id = request.id.clone();
    let mut passkey = SoftPasskey::new();
    let (status, body) = hosted.register(&browser, &passkey).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // One genuine assertion first, so the stored counter is non-zero.
    let (status, body) = hosted.confirm_request(&browser, &mut passkey, &id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = hosted.approve(&browser, &request.id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = hosted.raise(&browser).await;
    let id = request.id.clone();

    let other_session = hosted.sign_in(&account).await;
    let other_options = hosted.request_options(&other_session, &id).await;
    let cases: Vec<(&str, Forge, &str)> = vec![
        (
            "another RP ID's hash",
            Forge {
                rp_id: "evil.example.test",
                ..Forge::default()
            },
            "RP ID hash does not match",
        ),
        (
            "UV without UP",
            Forge {
                flags: UV,
                ..Forge::default()
            },
            "did not verify the user",
        ),
        (
            "UP without UV",
            Forge {
                flags: UP,
                ..Forge::default()
            },
            "did not verify the user",
        ),
        (
            "a challenge the server never issued",
            Forge {
                challenge: Some(B64.encode(b"ah-apr-areq6\0approval_request\0forged\0")),
                ..Forge::default()
            },
            "not one issued to this caller",
        ),
        (
            "a challenge issued to another session of the person",
            Forge {
                challenge: Some(
                    other_options["publicKey"]["challenge"].as_str().unwrap().to_string(),
                ),
                ..Forge::default()
            },
            "not one issued to this caller",
        ),
        (
            "another origin",
            Forge {
                origin: "https://evil.example.test",
                ..Forge::default()
            },
            "origin does not match",
        ),
        (
            "a webauthn.create client data",
            Forge {
                ceremony: "webauthn.create",
                ..Forge::default()
            },
            "wrong ceremony type",
        ),
        (
            "a key that is not the registered one",
            Forge {
                key: Some(SigningKey::random(&mut rand::rngs::OsRng)),
                ..Forge::default()
            },
            "signature does not verify",
        ),
        (
            "authenticator data changed after signing",
            Forge {
                tamper: Tamper::AuthenticatorData,
                ..Forge::default()
            },
            "signature does not verify",
        ),
        (
            "clientDataJSON changed after signing",
            Forge {
                tamper: Tamper::ClientData,
                ..Forge::default()
            },
            "signature does not verify",
        ),
    ];
    for (what, forge, reason) in cases {
        let options = hosted.request_options(&browser, &id).await;
        let forged = passkey.forge(&options, forge);
        let (status, body) = hosted.assertion(&browser, &forged).await;
        log.record(format_args!("{what}: {status} {body}"));
        assert_eq!(status, StatusCode::FORBIDDEN, "{what}: {body}");
        assert!(text(&body).contains("APR-AREQ6"), "{what}: {body}");
        assert!(
            text(&body).contains(reason),
            "{what}: expected {reason:?} in {body}"
        );
        let (status, body) = hosted.approve(&browser, &id).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{what} confirmed nobody: {body}"
        );
    }

    // A challenge spent by a failed assertion answers nothing afterwards,
    // not even a genuine assertion.
    let options = hosted.request_options(&browser, &id).await;
    let (status, body) = hosted.assertion(&browser, &passkey.assert_with(&options, UP, None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = hosted.assertion(&browser, &passkey.assert(&options)).await;
    log.record(format_args!("a consumed challenge: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        text(&body).contains("not one issued to this caller"),
        "{body}"
    );
    assert_eq!(
        hosted.request(&browser, &id).await.status,
        LoginStatus::Pending
    );

    // None of these disabled the passkey: a genuine assertion decides.
    let (status, body) = hosted.confirm_request(&browser, &mut passkey, &id).await;
    log.record(format_args!("genuine after the refusals: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = hosted.approve(&browser, &id).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A lower counter is refused and disables the passkey.
    let request = hosted.raise(&browser).await;
    let options = hosted.request_options(&browser, &request.id).await;
    let lower = passkey.counter - 1;
    let (status, body) = hosted
        .assertion(
            &browser,
            &passkey.assert_with(&options, UP | UV, Some(lower)),
        )
        .await;
    log.record(format_args!("a lower counter: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        text(&body).contains("signature counter went backwards"),
        "{body}"
    );
    let (status, body) = hosted
        .assertion_options(
            &browser,
            &json!({ "purpose": "approval_request", "requestId": request.id }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "disabled: {body}");

    // Another person, whose authenticator keeps no counter: 0 after 0 is
    // accepted (WebAuthn §6.1.1), and once it reports one, an equal
    // non-zero counter is refused.
    let second = hosted.sign_up().await;
    let browser = hosted.sign_in(&second).await;
    let mut passkey = SoftPasskey::new();
    let (status, body) = hosted.register(&browser, &passkey).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let request = hosted.raise(&browser).await;
    for (counter, accepted) in [(0, true), (0, true), (3, true), (3, false)] {
        let options = hosted.request_options(&browser, &request.id).await;
        let (status, body) = hosted
            .assertion(
                &browser,
                &passkey.assert_with(&options, UP | UV, Some(counter)),
            )
            .await;
        log.record(format_args!("counter {counter}: {status} {body}"));
        if accepted {
            assert_eq!(status, StatusCode::OK, "counter {counter}: {body}");
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN, "counter {counter}: {body}");
            assert!(
                text(&body).contains("signature counter went backwards"),
                "{body}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The payment capability

fn pay_spec() -> GrantSpec {
    GrantSpec {
        capability: Capability::Pay,
        limits: CapabilityLimits {
            max_per_step_minor: Some(10_000),
            currency: Some("USD".into()),
            ..Default::default()
        },
        cancel_window_seconds: Some(0),
        expires_at: None,
        duration_seconds: Some(3_600),
        deny: false,
    }
}

fn ceiling(capability: Capability) -> CeilingEntry {
    CeilingEntry {
        capability,
        limits: CapabilityLimits {
            max_per_step_minor: Some(100_000),
            currency: Some("USD".into()),
            ..Default::default()
        },
        min_cancel_window_seconds: None,
        max_duration_seconds: None,
    }
}

impl Hosted {
    async fn grant(&self, browser: &Browser, grants: Vec<GrantSpec>) -> (StatusCode, Value) {
        let body = CreateCapabilityGrants {
            session_id: self.session_id.clone(),
            profile: None,
            grants,
        };
        self.post(
            browser,
            "/api/v1/capability-grants",
            &serde_json::to_value(&body).unwrap(),
        )
        .await
    }

    async fn put_policy(
        &self,
        browser: &Browser,
        body: &CapabilityPolicyBody,
    ) -> (StatusCode, Value) {
        self.call(
            browser,
            reqwest::Method::PUT,
            "/api/v1/capability-policy/workspace",
            Some(&serde_json::to_value(body).unwrap()),
        )
        .await
    }

    /// A user-verified assertion for granting the payment capability.
    async fn confirm_payment(
        &self,
        browser: &Browser,
        passkey: &mut SoftPasskey,
    ) -> (StatusCode, Value) {
        let (status, options) = self
            .assertion_options(browser, &json!({ "purpose": "payment_capability" }))
            .await;
        assert_eq!(status, StatusCode::OK, "{options}");
        self.assertion(browser, &passkey.assert(&options)).await
    }
}

#[test]
fn payment_capability_grantable_hosted_only_with_passkey() {
    on_entrypoint_stack(payment_capability_grantable_hosted_only_with_passkey_body);
}

async fn payment_capability_grantable_hosted_only_with_passkey_body() {
    let mut log = FailureLog::new(
        "approval-person-passkey",
        "payment-capability-grantable-hosted-only-with-passkey",
    );
    let hosted = start_hosted(ORIGIN).await;
    let account = hosted.sign_up().await;
    let browser = hosted.sign_in(&account).await;
    let ceilings = CapabilityPolicyBody {
        ceiling: vec![ceiling(Capability::Pay), ceiling(Capability::SolveCaptcha)],
        ..Default::default()
    };
    let (status, body) = hosted.put_policy(&browser, &ceilings).await;
    assert!(status.is_success(), "{status} {body}");

    // No registered passkey: the payment capability is refused, naming
    // APR-AREQ6; another capability is granted.
    let (status, body) = hosted.grant(&browser, vec![pay_spec()]).await;
    log.record(format_args!(
        "payment grant without a passkey: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(text(&body).contains("APR-AREQ6"), "{body}");
    assert!(text(&body).contains("registered passkey"), "{body}");
    let captcha = GrantSpec {
        capability: Capability::SolveCaptcha,
        ..pay_spec()
    };
    let (status, body) = hosted.grant(&browser, vec![captcha]).await;
    log.record(format_args!("captcha grant: {status} {body}"));
    assert!(status.is_success(), "{status} {body}");

    // With a registered passkey but no assertion: still refused.
    let mut passkey = SoftPasskey::new();
    let (status, body) = hosted.register(&browser, &passkey).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = hosted.grant(&browser, vec![pay_spec()]).await;
    log.record(format_args!(
        "payment grant without an assertion: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(text(&body).contains("APR-AREQ6"), "{body}");
    assert!(text(&body).contains("passkey assertion"), "{body}");

    // An assertion without user verification earns nothing.
    let (status, options) = hosted
        .assertion_options(&browser, &json!({ "purpose": "payment_capability" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = hosted.assertion(&browser, &passkey.assert_with(&options, UP, None)).await;
    log.record(format_args!(
        "payment assertion without UV: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = hosted.grant(&browser, vec![pay_spec()]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A user-verified assertion: the grant is made, once.
    let (status, body) = hosted.confirm_payment(&browser, &mut passkey).await;
    log.record(format_args!("payment assertion: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["purpose"], "payment_capability");
    let (status, body) = hosted.grant(&browser, vec![pay_spec()]).await;
    log.record(format_args!(
        "payment grant with the passkey: {status} {body}"
    ));
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = hosted.grant(&browser, vec![pay_spec()]).await;
    log.record(format_args!("a second payment grant: {status} {body}"));
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "each grant needs its own assertion: {body}"
    );

    // A confirmation earned in one browser session does not serve another.
    let second = hosted.sign_in(&account).await;
    let (status, body) = hosted.confirm_payment(&browser, &mut passkey).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = hosted.grant(&second, vec![pay_spec()]).await;
    log.record(format_args!(
        "payment grant from another session: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A workspace default that pays needs the same.
    let paying_default = CapabilityPolicyBody {
        defaults: vec![pay_spec()],
        ..ceilings.clone()
    };
    let (status, body) = hosted.put_policy(&second, &paying_default).await;
    log.record(format_args!(
        "paying default without an assertion: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(text(&body).contains("APR-AREQ6"), "{body}");
    let (status, body) = hosted.put_policy(&browser, &paying_default).await;
    log.record(format_args!(
        "paying default with the assertion: {status} {body}"
    ));
    assert!(status.is_success(), "{status} {body}");

    // An agent cannot ask for a payment assertion.
    let (status, body) = hosted
        .post_as_agent(
            &browser.org,
            "/api/v1/person-passkeys/assertion/options",
            &json!({ "purpose": "payment_capability" }),
        )
        .await;
    log.record(format_args!("agent payment options: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Another passkey is registered only with an existing one's confirmation.
    let extra = SoftPasskey::new();
    let (status, body) = hosted.register(&browser, &extra).await;
    log.record(format_args!(
        "second passkey without confirmation: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, options) = hosted
        .assertion_options(&browser, &json!({ "purpose": "passkey_registration" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = hosted.assertion(&browser, &passkey.assert(&options)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = hosted.register(&browser, &extra).await;
    log.record(format_args!(
        "second passkey with confirmation: {status} {body}"
    ));
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // A hosted deployment without a passkey relying party (no https origin)
    // does not meet APR-AREQ6 and grants no payment capability at all.
    let plain = start_hosted("http://app.example.test").await;
    let account = plain.sign_up().await;
    let plain_browser = plain.sign_in(&account).await;
    let (status, body) = plain.put_policy(&plain_browser, &ceilings).await;
    assert!(status.is_success(), "{status} {body}");
    let (status, body) = plain.grant(&plain_browser, vec![pay_spec()]).await;
    log.record(format_args!(
        "payment grant without a relying party: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(text(&body).contains("relying party"), "{body}");
}

/// Run a test body on `ah_core`'s entrypoint stack, with a two-worker runtime
/// whose workers get the same stack. A test that starts a hosted server from
/// its body overflows the default 2 MiB test-thread stack in a debug build
/// (`issues/2026-11-21-rest-task-harness-tests-overflow-their-stack-in-the-servers-router-layering.org`);
/// this is that issue's workaround, as `evaluation_scheduler_rest.rs` uses it,
/// until the harness or the router is fixed.
fn on_entrypoint_stack<F: std::future::Future<Output = ()> + 'static>(body: fn() -> F) {
    ah_core::async_entrypoint::run_on_entrypoint_stack("passkey-test", move || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
            .enable_all()
            .build()
            .expect("build the test's runtime")
            .block_on(Box::pin(body()));
    })
    .expect("start the test's thread");
}

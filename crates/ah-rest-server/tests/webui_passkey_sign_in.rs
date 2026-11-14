// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests of the WebUI passkey sign-in of the OSS single-user hub
//! (`specs/Self-Hosted-Fleet.md` §3.9, step 2b), and of the three sign-in
//! modes (`webui.sign-in`).
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies`, real
//! SQLite in a temporary directory) is served on loopback TCP, with an API key
//! so REST authentication is on. The password file and the passkey file are
//! real files in that directory, written by the production code. The relying
//! party is the production `detect_passkey_relying_party` applied to a
//! configuration document that names a `home.arpa` host.
//!
//! Mocks and fixtures, and why each is needed:
//! - The browser's WebAuthn ceremony is performed by the repo's own ES256
//!   software authenticator, `ah_authenticator::SoftTokenCredential` and
//!   `SoftTokenAssertionSigner`, which produce genuine assertions with a real
//!   P-256 key and the spec's `clientDataJSON` and `authenticatorData` layout.
//!   No crate stands in for the signature.
//! - The registration response (the `attestationObject`) is encoded in the test
//!   with CBOR, because no browser runs here. It carries the same key the
//!   soft authenticator signs with, and the `none` attestation format, which
//!   the hub does not verify. That encoding is the one hand-built structure;
//!   the hub's parser is the code under test.
//! - An enrolment needs a WebUI session. In `password+passkey` and `passkey` modes
//!   no sign-in mints one before a passkey exists, so the tests mint the owner
//!   session in-process with `UiAuth::open_password_session`, the function the
//!   password step calls. It is a fixture for the enrolment only; every sign-in
//!   is over HTTP.
//! - The clock is not faked. Challenge expiry is checked at unit level with a
//!   passed clock (`webui_passkey` tests), because an end-to-end test cannot
//!   wait five minutes.

use std::{sync::Arc, time::Duration};

use ah_authenticator::{
    SoftTokenAssertionSigner, SoftTokenCredential, WebAuthnAssertionSigner as _,
};
use ah_rest_server::{
    Server, ServerConfig,
    data_auth::{UiAuth, UiCredentialKind},
    dependencies::DefaultServerDependencies,
    webui_passkey::{
        PASSKEY_FILE_NAME, WebuiSignInConfig, WebuiSignInMode, detect_passkey_relying_party,
    },
    webui_password::{PASSWORD_FILE_NAME, WebuiPasswordStore},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::task::JoinHandle;

const PASSWORD: &str = "a-long-invented-password";
const API_KEY: &str = "invented-api-key-for-the-webui-tests";
const RP_NAME: &str = "macbook-2012.home.arpa";
const RP_ORIGIN: &str = "https://macbook-2012.home.arpa";
const GUARDED_ROUTE: &str = "/api/v1/user/preferences";
const PASSWORD_ROUTE: &str = "/api/v1/auth/password/session";
const METHODS_ROUTE: &str = "/api/v1/auth/webui/sign-in";
const OPTIONS_ROUTE: &str = "/api/v1/auth/passkey/sign-in/options";
const PASSKEY_SIGN_IN_ROUTE: &str = "/api/v1/auth/passkey/sign-in/session";
const REG_OPTIONS_ROUTE: &str = "/api/v1/auth/passkey/registration/options";
const REG_ROUTE: &str = "/api/v1/auth/passkey/registration";

struct RunningServer {
    base: String,
    ui_auth: Arc<UiAuth>,
    password_file: std::path::PathBuf,
    passkey_file: std::path::PathBuf,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Start a single-user server in `mode`. With `named`, the relying party is
/// configured from the `home.arpa` name; without it, no passkey is offered.
async fn start_server(mode: WebuiSignInMode, named: bool) -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let password_file = temp.path().join(PASSWORD_FILE_NAME);
    let passkey_file = temp.path().join(PASSKEY_FILE_NAME);
    let relying_party = if named {
        detect_passkey_relying_party(&json!({"webui": {"assigned-name": RP_NAME}}))
    } else {
        None
    };
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        api_key: Some(API_KEY.to_string()),
        webui_password_path: Some(password_file.clone()),
        webui_sign_in: WebuiSignInConfig {
            mode,
            relying_party,
            passkey_file: Some(passkey_file.clone()),
        },
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let ui_auth = Arc::clone(&state.ui_auth);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let healthz = format!("{base}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    RunningServer {
        base,
        ui_auth,
        password_file,
        passkey_file,
        handle,
        _temp: temp,
    }
}

impl RunningServer {
    fn set_password(&self) {
        WebuiPasswordStore::new(Some(self.password_file.clone()))
            .set(PASSWORD)
            .expect("store the password");
    }

    /// POST a JSON body, optionally with the session cookie, as the WebUI does
    /// (`Sec-Fetch-Site: same-origin`).
    async fn post(&self, path: &str, body: &Value, cookie: Option<&str>) -> reqwest::Response {
        let mut request = reqwest::Client::new()
            .post(format!("{}{path}", self.base))
            .header("sec-fetch-site", "same-origin")
            .json(body);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, format!("ah_ui_session={cookie}"));
        }
        request.send().await.expect("request")
    }

    async fn password_sign_in(&self, password: &str) -> reqwest::Response {
        self.post(PASSWORD_ROUTE, &json!({ "password": password }), None).await
    }

    /// Enrol a passkey with a session `cookie`, with the credential id of
    /// [`passkey_id_bytes`]. Returns the software authenticator's credential.
    async fn enrol(&self, cookie: &str) -> Enrolled {
        self.enrol_with_id(cookie, passkey_id_bytes()).await
    }

    async fn enrol_with_id(&self, cookie: &str, credential_id: Vec<u8>) -> Enrolled {
        let options = body_json(self.post(REG_OPTIONS_ROUTE, &json!({}), Some(cookie)).await).await;
        let challenge = B64.decode(options["challenge"].as_str().expect("challenge")).expect("b64");
        let credential = SoftTokenCredential::generate().expect("a P-256 credential");
        let client_data = json!({
            "type": "webauthn.create",
            "challenge": B64.encode(&challenge),
            "origin": RP_ORIGIN,
            "crossOrigin": false,
        })
        .to_string();
        let attestation = attestation_object(&credential.public_key_sec1, &credential_id);
        let body = json!({
            "nickname": "laptop",
            "credential": {
                "id": B64.encode(&credential_id),
                "type": "public-key",
                "response": {
                    "clientDataJSON": B64.encode(client_data.as_bytes()),
                    "attestationObject": B64.encode(&attestation),
                },
            },
        });
        let response = self.post(REG_ROUTE, &body, Some(cookie)).await;
        assert_eq!(
            response.status(),
            StatusCode::CREATED,
            "the passkey is enrolled"
        );
        Enrolled {
            pkcs8: credential.private_key_pkcs8_der.to_vec(),
            credential_id: B64.encode(&credential_id),
            signer: SoftTokenAssertionSigner::new(RP_NAME, credential_id).with_origin(RP_ORIGIN),
        }
    }

    /// Fetch passkey sign-in options (a fresh challenge).
    async fn sign_in_options(&self) -> Value {
        body_json(self.post(OPTIONS_ROUTE, &json!({}), None).await).await
    }
}

/// An enrolled software passkey: its private key (for the authenticator side
/// only) and the signer that produces its assertions.
struct Enrolled {
    pkcs8: Vec<u8>,
    credential_id: String,
    signer: SoftTokenAssertionSigner,
}

impl Enrolled {
    /// The `credential` of a sign-in, signed over `options`' challenge. The
    /// signer is reused so its counter keeps increasing, as a real key does.
    fn assertion(&mut self, options: &Value) -> Value {
        let challenge = B64.decode(options["challenge"].as_str().expect("challenge")).expect("b64");
        let assertion = self.signer_assert(&challenge);
        json!({
            "id": self.credential_id,
            "type": "public-key",
            "response": {
                "clientDataJSON": B64.encode(&assertion.client_data_json),
                "authenticatorData": B64.encode(&assertion.authenticator_data),
                "signature": B64.encode(&assertion.signature),
            },
        })
    }

    fn signer_assert(&mut self, challenge: &[u8]) -> ah_authenticator::WebAuthnAssertion {
        self.signer.assert(&self.pkcs8, challenge).expect("assert")
    }
}

/// The CBOR attestation object of a `none` registration: the authenticator
/// data carries the RP ID hash, the UP, UV and AT flags, a zero counter, an
/// all-zero AAGUID, the credential id and the COSE_Key of the public key.
fn attestation_object(sec1: &[u8], credential_id: &[u8]) -> Vec<u8> {
    use ciborium::value::{Integer, Value as Cbor};
    assert_eq!(sec1.len(), 65, "uncompressed P-256 point");
    let cose = Cbor::Map(vec![
        (
            Cbor::Integer(Integer::from(1i64)),
            Cbor::Integer(Integer::from(2i64)),
        ),
        (
            Cbor::Integer(Integer::from(3i64)),
            Cbor::Integer(Integer::from(-7i64)),
        ),
        (
            Cbor::Integer(Integer::from(-1i64)),
            Cbor::Integer(Integer::from(1i64)),
        ),
        (
            Cbor::Integer(Integer::from(-2i64)),
            Cbor::Bytes(sec1[1..33].to_vec()),
        ),
        (
            Cbor::Integer(Integer::from(-3i64)),
            Cbor::Bytes(sec1[33..65].to_vec()),
        ),
    ]);
    let mut cose_bytes = Vec::new();
    ciborium::ser::into_writer(&cose, &mut cose_bytes).expect("encode COSE key");

    let mut auth_data = Sha256::digest(RP_NAME.as_bytes()).to_vec();
    auth_data.push(0x45); // UP | UV | AT
    auth_data.extend_from_slice(&0u32.to_be_bytes());
    auth_data.extend_from_slice(&[0u8; 16]);
    auth_data.extend_from_slice(&(credential_id.len() as u16).to_be_bytes());
    auth_data.extend_from_slice(credential_id);
    auth_data.extend_from_slice(&cose_bytes);

    let object = Cbor::Map(vec![
        (Cbor::Text("fmt".into()), Cbor::Text("none".into())),
        (Cbor::Text("attStmt".into()), Cbor::Map(vec![])),
        (Cbor::Text("authData".into()), Cbor::Bytes(auth_data)),
    ]);
    let mut out = Vec::new();
    ciborium::ser::into_writer(&object, &mut out).expect("encode attestation");
    out
}

/// The `ah_ui_session` value a response sets, if any.
fn session_cookie(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| {
            value
                .strip_prefix("ah_ui_session=")
                .map(|rest| rest.split(';').next().unwrap_or_default().to_string())
        })
}

/// Wait longer than the largest backoff the throttle reaches in these tests
/// (after three failures from one address it is four seconds). The throttle
/// answers a sooner attempt with `429`, which is what the spec requires.
async fn wait_out_backoff() {
    tokio::time::sleep(Duration::from_secs(5)).await;
}

async fn body_json(response: reqwest::Response) -> Value {
    let text = response.text().await.expect("body");
    serde_json::from_str(&text).unwrap_or(Value::String(text))
}

/// A passkey sign-in body for `ticket` (or none) and `credential`.
fn sign_in_body(ticket: Option<&str>, credential: Value) -> Value {
    match ticket {
        Some(ticket) => json!({"ticket": ticket, "credential": credential}),
        None => json!({"credential": credential}),
    }
}

// ---------------------------------------------------------------------------
// (a) each mode: the right factors sign in, a missing or wrong one is refused.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn password_mode_signs_in_with_the_password_alone_and_offers_no_passkey_route() {
    let server = start_server(WebuiSignInMode::Password, true).await;
    server.set_password();

    let methods =
        body_json(reqwest::get(format!("{}{METHODS_ROUTE}", server.base)).await.expect("get"))
            .await;
    assert_eq!(methods["mode"], "password");
    assert_eq!(methods["password"], true);
    assert_eq!(methods["passkey"], false);

    let response = server.password_sign_in(PASSWORD).await;
    assert_eq!(
        response.status(),
        StatusCode::NO_CONTENT,
        "the password alone signs in"
    );
    assert!(session_cookie(&response).is_some());

    let options = server.post(OPTIONS_ROUTE, &json!({}), None).await;
    assert_eq!(
        options.status(),
        StatusCode::NOT_FOUND,
        "no passkey sign-in in password mode"
    );
}

#[tokio::test]
async fn passkey_mode_signs_in_with_a_passkey_alone_and_refuses_the_password_form() {
    let server = start_server(WebuiSignInMode::Passkey, true).await;
    server.set_password();
    // Enrolment needs a WebUI session. The session is minted in-process
    // (see the file header), because passkey-only mode has no password step.
    let cookie = server
        .ui_auth
        .open_password_session()
        .await
        .expect("an owner session for the enrolment");

    let mut passkey = server.enrol(&cookie).await;

    let refused = server.password_sign_in(PASSWORD).await;
    assert_eq!(
        refused.status(),
        StatusCode::NOT_FOUND,
        "the password form is not offered"
    );

    let options = server.sign_in_options().await;
    let body = sign_in_body(None, passkey.assertion(&options));
    let response = server.post(PASSKEY_SIGN_IN_ROUTE, &body, None).await;
    assert_eq!(
        response.status(),
        StatusCode::NO_CONTENT,
        "the passkey alone signs in"
    );
    assert!(session_cookie(&response).is_some());
}

#[tokio::test]
async fn password_and_passkey_mode_requires_both_factors_in_one_flow() {
    let server = start_server(WebuiSignInMode::PasswordAndPasskey, true).await;
    server.set_password();
    // Enrolment needs a session, and in this mode a session needs both factors.
    // The owner session is minted by the control-socket path here.
    let cookie = server.ui_auth.open_password_session().await.expect("enrolment session");
    let mut passkey = server.enrol(&cookie).await;

    // The password alone does not sign in: it returns a ticket and no cookie.
    let step_one = server.password_sign_in(PASSWORD).await;
    assert_eq!(step_one.status(), StatusCode::OK);
    assert!(
        session_cookie(&step_one).is_none(),
        "the password step sets no session"
    );
    let ticket = body_json(step_one).await["ticket"].as_str().expect("a ticket").to_string();

    // A wrong password gets no ticket.
    let wrong = server.password_sign_in("not-the-password-at-all").await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    // The passkey without the ticket is refused.
    wait_out_backoff().await;
    let options = server.sign_in_options().await;
    let no_ticket = server
        .post(
            PASSKEY_SIGN_IN_ROUTE,
            &sign_in_body(None, passkey.assertion(&options)),
            None,
        )
        .await;
    assert_eq!(
        no_ticket.status(),
        StatusCode::UNAUTHORIZED,
        "the ticket is required"
    );

    // Both factors: the ticket and a passkey assertion sign in.
    wait_out_backoff().await;
    let options = server.sign_in_options().await;
    let both = server
        .post(
            PASSKEY_SIGN_IN_ROUTE,
            &sign_in_body(Some(&ticket), passkey.assertion(&options)),
            None,
        )
        .await;
    assert_eq!(
        both.status(),
        StatusCode::NO_CONTENT,
        "both factors sign in"
    );
    assert!(session_cookie(&both).is_some());
}

#[tokio::test]
async fn password_and_passkey_mode_refuses_a_wrong_passkey_and_a_replayed_ticket() {
    let server = start_server(WebuiSignInMode::PasswordAndPasskey, true).await;
    server.set_password();
    let cookie = server.ui_auth.open_password_session().await.expect("enrolment session");
    let mut passkey = server.enrol(&cookie).await;
    // A second authenticator that was never enrolled.
    let mut stranger = unenrolled(vec![0xEE; 16]);

    let ticket = body_json(server.password_sign_in(PASSWORD).await).await["ticket"]
        .as_str()
        .expect("ticket")
        .to_string();
    let options = server.sign_in_options().await;
    let wrong_passkey = server
        .post(
            PASSKEY_SIGN_IN_ROUTE,
            &sign_in_body(Some(&ticket), stranger.assertion(&options)),
            None,
        )
        .await;
    assert_eq!(
        wrong_passkey.status(),
        StatusCode::UNAUTHORIZED,
        "an unenrolled key is refused"
    );

    // The ticket is spent even though the passkey failed: a retry needs the
    // password again, and the same ticket cannot be replayed.
    wait_out_backoff().await;
    let options = server.sign_in_options().await;
    let spent = server
        .post(
            PASSKEY_SIGN_IN_ROUTE,
            &sign_in_body(Some(&ticket), passkey.assertion(&options)),
            None,
        )
        .await;
    assert_eq!(
        spent.status(),
        StatusCode::UNAUTHORIZED,
        "a ticket is single use"
    );
}

#[tokio::test]
async fn a_passkey_offered_without_a_home_name_is_not_offered_at_all() {
    let server = start_server(WebuiSignInMode::Passkey, false).await;
    let methods =
        body_json(reqwest::get(format!("{}{METHODS_ROUTE}", server.base)).await.expect("get"))
            .await;
    assert_eq!(methods["mode"], "passkey");
    assert_eq!(methods["passkey"], false, "no relying party, so no passkey");
    let response = server.sign_in_options().await;
    assert_eq!(response["error"], "sign_in_method_not_offered");
}

#[tokio::test]
async fn a_passkey_attempt_inside_the_backoff_is_throttled_with_retry_after() {
    let server = start_server(WebuiSignInMode::Passkey, true).await;
    server.set_password();
    let cookie = server.ui_auth.open_password_session().await.expect("enrolment session");
    let mut passkey = server.enrol(&cookie).await;
    let mut stranger = unenrolled(vec![0xEE; 16]);

    let options = server.sign_in_options().await;
    let refused = server
        .post(
            PASSKEY_SIGN_IN_ROUTE,
            &sign_in_body(None, stranger.assertion(&options)),
            None,
        )
        .await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

    // The next attempt from the same address comes inside the one-second backoff.
    let options = server.sign_in_options().await;
    let throttled = server
        .post(
            PASSKEY_SIGN_IN_ROUTE,
            &sign_in_body(None, passkey.assertion(&options)),
            None,
        )
        .await;
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_after = throttled
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.parse::<u64>().ok())
        .expect("a Retry-After in whole seconds");
    assert!(retry_after >= 1);
}

// ---------------------------------------------------------------------------
// (b) a passkey challenge cannot be replayed.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_passkey_assertion_cannot_be_replayed() {
    let server = start_server(WebuiSignInMode::Passkey, true).await;
    server.set_password();
    let cookie = server.ui_auth.open_password_session().await.expect("enrolment session");
    let mut passkey = server.enrol(&cookie).await;

    let options = server.sign_in_options().await;
    let credential = passkey.assertion(&options);
    let first = server
        .post(
            PASSKEY_SIGN_IN_ROUTE,
            &sign_in_body(None, credential.clone()),
            None,
        )
        .await;
    assert_eq!(first.status(), StatusCode::NO_CONTENT);

    let replay = server.post(PASSKEY_SIGN_IN_ROUTE, &sign_in_body(None, credential), None).await;
    assert_eq!(
        replay.status(),
        StatusCode::UNAUTHORIZED,
        "the same assertion is refused"
    );
}

// ---------------------------------------------------------------------------
// (c) origin and RP ID mismatch are refused.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_assertion_for_another_origin_is_refused() {
    let server = start_server(WebuiSignInMode::Passkey, true).await;
    server.set_password();
    let cookie = server.ui_auth.open_password_session().await.expect("enrolment session");
    let mut passkey = server.enrol(&cookie).await;

    // The same key, asked to sign for a plain-HTTP origin of the same host:
    // the ceremony is refused, and so is any other origin.
    for (index, origin) in [
        "http://macbook-2012.home.arpa",
        "https://evil.home.arpa",
        "https://macbook-2012.home.arpa:8443",
    ]
    .into_iter()
    .enumerate()
    {
        // Each refusal is a failed attempt from this address, so the next one
        // waits out the backoff (`webui_password::SignInThrottle`).
        if index > 0 {
            wait_out_backoff().await;
        }
        let options = server.sign_in_options().await;
        let other = SoftTokenAssertionSigner::new(RP_NAME, passkey_id_bytes()).with_origin(origin);
        let challenge = B64.decode(options["challenge"].as_str().expect("challenge")).expect("b64");
        let assertion = { other.assert(&passkey.pkcs8, &challenge).expect("assert") };
        let credential = json!({
            "id": passkey.credential_id,
            "type": "public-key",
            "response": {
                "clientDataJSON": B64.encode(&assertion.client_data_json),
                "authenticatorData": B64.encode(&assertion.authenticator_data),
                "signature": B64.encode(&assertion.signature),
            },
        });
        let response =
            server.post(PASSKEY_SIGN_IN_ROUTE, &sign_in_body(None, credential), None).await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "origin {origin} is refused"
        );
    }

    // The configured origin still signs in, so the refusals are the origin's.
    wait_out_backoff().await;
    let options = server.sign_in_options().await;
    let good = server
        .post(
            PASSKEY_SIGN_IN_ROUTE,
            &sign_in_body(None, passkey.assertion(&options)),
            None,
        )
        .await;
    assert_eq!(good.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn an_assertion_for_another_rp_id_is_refused() {
    let server = start_server(WebuiSignInMode::Passkey, true).await;
    server.set_password();
    let cookie = server.ui_auth.open_password_session().await.expect("enrolment session");
    let passkey = server.enrol(&cookie).await;

    let options = server.sign_in_options().await;
    let challenge = B64.decode(options["challenge"].as_str().expect("challenge")).expect("b64");
    // An authenticator that signs for a different RP ID, with the right origin.
    let assertion = {
        SoftTokenAssertionSigner::new("other.home.arpa", passkey_id_bytes())
            .with_origin(RP_ORIGIN)
            .assert(&passkey.pkcs8, &challenge)
            .expect("assert")
    };
    let credential = json!({
        "id": passkey.credential_id,
        "type": "public-key",
        "response": {
            "clientDataJSON": B64.encode(&assertion.client_data_json),
            "authenticatorData": B64.encode(&assertion.authenticator_data),
            "signature": B64.encode(&assertion.signature),
        },
    });
    let response = server.post(PASSKEY_SIGN_IN_ROUTE, &sign_in_body(None, credential), None).await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "the RP ID hash is checked"
    );
}

// ---------------------------------------------------------------------------
// (d) plain-HTTP, non-localhost origin: no passkey (OQ-PWL1 default).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_hub_refuses_passkey_sign_in_from_a_plain_http_origin() {
    let server = start_server(WebuiSignInMode::Passkey, true).await;
    server.set_password();
    let cookie = server.ui_auth.open_password_session().await.expect("enrolment session");
    let passkey = server.enrol(&cookie).await;

    // A page on http://<name>.home.arpa is not a secure context, so a browser
    // cannot run the ceremony there. Were a ceremony run with that origin, the
    // origin check refuses it: the RP origin is https only.
    let options = server.sign_in_options().await;
    let challenge = B64.decode(options["challenge"].as_str().expect("challenge")).expect("b64");
    let assertion = {
        SoftTokenAssertionSigner::new(RP_NAME, passkey_id_bytes())
            .with_origin("http://macbook-2012.home.arpa")
            .assert(&passkey.pkcs8, &challenge)
            .expect("assert")
    };
    let credential = json!({
        "id": passkey.credential_id,
        "type": "public-key",
        "response": {
            "clientDataJSON": B64.encode(&assertion.client_data_json),
            "authenticatorData": B64.encode(&assertion.authenticator_data),
            "signature": B64.encode(&assertion.signature),
        },
    });
    let response = server.post(PASSKEY_SIGN_IN_ROUTE, &sign_in_body(None, credential), None).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------
// (e) the password-only path is unchanged (its own file covers the rest).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_api_key_and_the_login_code_still_work_in_passkey_mode() {
    let server = start_server(WebuiSignInMode::Passkey, true).await;
    let code = server.ui_auth.mint(UiCredentialKind::LoginCode).expect("a login code");
    let exchanged = server
        .ui_auth
        .exchange_login_code(&code)
        .await
        .expect("exchange")
        .expect("a session")
        .0;
    assert!(server.ui_auth.authenticate_web_session(&exchanged).is_some());

    let response = reqwest::Client::new()
        .get(format!("{}{GUARDED_ROUTE}", server.base))
        .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
        .send()
        .await
        .expect("request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the api key is unchanged"
    );
}

// ---------------------------------------------------------------------------
// (f) only public material is on disk, owner-only.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_passkey_file_holds_public_material_only_and_is_owner_only() {
    let server = start_server(WebuiSignInMode::Passkey, true).await;
    server.set_password();
    let cookie = server.ui_auth.open_password_session().await.expect("enrolment session");
    let passkey = server.enrol(&cookie).await;

    let bytes = std::fs::read(&server.passkey_file).expect("the passkey file");
    let text = String::from_utf8(bytes.clone()).expect("utf8");
    assert!(text.contains("publicKey"), "the public key is stored");
    assert!(
        text.contains(&passkey.credential_id),
        "the credential id is stored"
    );
    // The authenticator's private key (PKCS#8 DER) never reaches the hub.
    let private_b64 = B64.encode(&passkey.pkcs8);
    assert!(!text.contains(&private_b64), "no private key on disk");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&server.passkey_file).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the passkey file is owner-only");
    }
}

// ---------------------------------------------------------------------------
// (g) enrolment: only a WebUI session may add a passkey, and the first one is
// enrolled in password mode.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_api_key_cannot_enrol_a_passkey() {
    let server = start_server(WebuiSignInMode::Password, true).await;
    server.set_password();
    let client = reqwest::Client::new();
    for path in [REG_OPTIONS_ROUTE, REG_ROUTE] {
        let response = client
            .post(format!("{}{path}", server.base))
            .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
            .header("sec-fetch-site", "same-origin")
            .json(&json!({}))
            .send()
            .await
            .expect("request");
        assert!(
            matches!(
                response.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ),
            "{path} refuses an api key, got {}",
            response.status()
        );
    }
    assert!(!server.passkey_file.exists(), "no passkey was enrolled");
}

#[tokio::test]
async fn the_first_passkey_is_enrolled_in_password_mode() {
    let server = start_server(WebuiSignInMode::Password, true).await;
    server.set_password();
    let cookie = server.ui_auth.open_password_session().await.expect("an owner session");
    let _passkey = server.enrol(&cookie).await;

    let methods =
        body_json(reqwest::get(format!("{}{METHODS_ROUTE}", server.base)).await.expect("get"))
            .await;
    assert_eq!(methods["enrol"], true, "enrolment is offered");
    assert_eq!(
        methods["passkey"], false,
        "passkey sign-in stays off in password mode"
    );
}

#[tokio::test]
async fn password_and_passkey_without_a_home_name_issues_no_ticket() {
    let server = start_server(WebuiSignInMode::PasswordAndPasskey, false).await;
    server.set_password();
    let response = server.password_sign_in(PASSWORD).await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "the password is refused, so no ticket strands the user"
    );
    let body = body_json(response).await;
    assert!(body["ticket"].is_null(), "no ticket is issued");
}

/// The 16 bytes the enrolment in [`RunningServer::enrol`] uses as the id.
fn passkey_id_bytes() -> Vec<u8> {
    (1u8..=16).collect()
}

/// A software authenticator whose key is never enrolled with the hub.
fn unenrolled(credential_id: Vec<u8>) -> Enrolled {
    let credential = SoftTokenCredential::generate().expect("a P-256 credential");
    Enrolled {
        pkcs8: credential.private_key_pkcs8_der.to_vec(),
        credential_id: B64.encode(&credential_id),
        signer: SoftTokenAssertionSigner::new(RP_NAME, credential_id).with_origin(RP_ORIGIN),
    }
}

/// The `Set-Cookie` of `response`, whole.
fn set_cookie_header(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("a Set-Cookie")
        .to_string()
}

/// WSIGN-AREQ4: in `password+passkey` mode "Keep me signed in" is chosen once,
/// on the password step; the ticket carries it, and a value sent to the
/// passkey step with a ticket is ignored either way.
#[tokio::test]
async fn webui_keep_signed_in_rides_the_ticket() {
    let server = start_server(WebuiSignInMode::PasswordAndPasskey, true).await;
    server.set_password();
    let cookie = server.ui_auth.open_password_session().await.expect("enrolment session");
    let mut passkey = server.enrol(&cookie).await;

    // Kept on the password step, "not kept" claimed on the passkey step: kept.
    let step_one = server
        .post(
            PASSWORD_ROUTE,
            &json!({"password": PASSWORD, "keepSignedIn": true}),
            None,
        )
        .await;
    assert_eq!(step_one.status(), StatusCode::OK);
    let ticket = body_json(step_one).await["ticket"].as_str().expect("a ticket").to_string();
    let options = server.sign_in_options().await;
    let mut body = sign_in_body(Some(&ticket), passkey.assertion(&options));
    body["keepSignedIn"] = json!(false);
    let kept = server.post(PASSKEY_SIGN_IN_ROUTE, &body, None).await;
    assert_eq!(kept.status(), StatusCode::NO_CONTENT);
    let cookie = set_cookie_header(&kept);
    assert!(
        cookie.contains("Max-Age="),
        "the ticket's choice wins: {cookie}"
    );

    // Not kept on the password step, "kept" claimed on the passkey step: not kept.
    let step_one = server.password_sign_in(PASSWORD).await;
    assert_eq!(step_one.status(), StatusCode::OK);
    let ticket = body_json(step_one).await["ticket"].as_str().expect("a ticket").to_string();
    let options = server.sign_in_options().await;
    let mut body = sign_in_body(Some(&ticket), passkey.assertion(&options));
    body["keepSignedIn"] = json!(true);
    let browser = server.post(PASSKEY_SIGN_IN_ROUTE, &body, None).await;
    assert_eq!(browser.status(), StatusCode::NO_CONTENT);
    let cookie = set_cookie_header(&browser);
    assert!(
        !cookie.contains("Max-Age"),
        "a browser-length session: {cookie}"
    );
}

/// A password change through the admin path (every session revoked) refuses a
/// sign-in that read the revocation generation before it, so a sign-in that
/// proved the old password cannot mint a session after the change.
#[tokio::test]
async fn a_sign_in_that_spans_a_password_change_mints_nothing() {
    let server = start_server(WebuiSignInMode::Password, false).await;
    let sessions = server.ui_auth.web_sessions();
    let before = sessions.generation();
    sessions.revoke_all().await.expect("revoke all");
    let refused = sessions
        .open_if_current(
            ah_rest_server::webui_session::WebSessionMethod::Password,
            false,
            Some(before),
        )
        .await;
    assert!(refused.is_err(), "the old generation mints nothing");
    let current = sessions.generation();
    assert!(
        sessions
            .open_if_current(
                ah_rest_server::webui_session::WebSessionMethod::Password,
                false,
                Some(current)
            )
            .await
            .is_ok()
    );
}

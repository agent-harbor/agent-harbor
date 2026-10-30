// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A loopback stand-in for Codex's sign-in server (`auth.openai.com`), for
//! the vault account credential suites through `#[path]`.
//!
//! It speaks what `codex login --device-auth` and Codex's refresh speak
//! (`codex-rs/login/src/device_code_auth.rs`, `server.rs`):
//!
//! - `POST /api/accounts/deviceauth/usercode` `{client_id}` answers
//!   `{device_auth_id, user_code, interval}` (`404` while the flow is
//!   disabled, [`FakeCodexAuth::disable_device_code`]);
//! - `POST /api/accounts/deviceauth/token` `{device_auth_id, user_code}`
//!   answers `403` until the operator "confirms" (after a set number of
//!   polls), then `{authorization_code, code_challenge, code_verifier}`;
//! - `POST /oauth/token` takes the authorization-code exchange (form
//!   encoded, with the PKCE verifier) and the refresh grant (JSON, as Codex
//!   sends it, or form encoded), and answers a token set.
//!
//! Every sign-in starts a **token family**; a refresh retires the presented
//! refresh token and issues the next; presenting a retired one revokes the
//! whole family (refresh-token reuse detection, RFC 9700 §4.14.2), as the
//! real provider does. Every refresh token presented is recorded, so a test
//! asserts that no token was used twice and no family was revoked.
//! Justification: a test must never present a token to a real provider.
//!
//! The id tokens are unsigned JWTs carrying the ChatGPT account and user ids
//! the test sets ([`FakeCodexAuth::set_identity`]); every token is a fake
//! test value.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use base64::Engine as _;
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

/// One token family: the sign-in it started from and its refreshes.
#[derive(Debug, Clone, Default)]
pub struct Family {
    /// The refresh token valid now.
    pub current: String,
    /// Every refresh token it issued before `current`.
    pub retired: Vec<String>,
    /// Revoked for refresh-token reuse.
    pub revoked: bool,
    /// The identity it was issued for.
    pub account_id: String,
    pub user_id: String,
}

#[derive(Debug, Default)]
struct DeviceCodeState {
    user_code: String,
    polls: usize,
    code: String,
}

#[derive(Debug, Default)]
struct AuthState {
    account_id: String,
    user_id: String,
    approve_after_polls: usize,
    device_code_disabled: bool,
    device_codes: BTreeMap<String, DeviceCodeState>,
    /// authorization code -> PKCE verifier.
    codes: BTreeMap<String, String>,
    families: Vec<Family>,
    /// Every refresh token presented, with its family.
    presented: Vec<(usize, String)>,
    reuse_detected: usize,
    /// Every request that starts or continues a sign-in: a user-code
    /// request, a device-token poll and an authorization-code exchange.
    sign_in_requests: usize,
    counter: usize,
}

impl AuthState {
    fn next(&mut self, what: &str) -> String {
        self.counter += 1;
        format!("fake-{what}-{:04}", self.counter)
    }

    /// Start a token family for the current identity; its token answer.
    fn sign_in(&mut self) -> Value {
        let refresh = self.next("refresh-family");
        self.families.push(Family {
            current: refresh.clone(),
            retired: Vec::new(),
            revoked: false,
            account_id: self.account_id.clone(),
            user_id: self.user_id.clone(),
        });
        let family = self.families.len() - 1;
        self.answer(family)
    }

    fn answer(&mut self, family: usize) -> Value {
        let access = self.next("access");
        let family = &self.families[family];
        json!({
            "id_token": jwt(&json!({
                "exp": 4_102_444_800_i64,
                "https://api.openai.com/auth": {
                    "chatgpt_account_id": family.account_id,
                    "chatgpt_user_id": family.user_id,
                    "chatgpt_plan_type": "plus",
                },
            })),
            "access_token": jwt(&json!({"exp": 4_102_444_800_i64, "jti": access})),
            "refresh_token": family.current,
            "token_type": "Bearer",
            "expires_in": 3600,
        })
    }
}

/// An unsigned JWT carrying `claims`.
pub fn jwt(claims: &Value) -> String {
    let encode = |value: &Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(value).expect("claims"))
    };
    format!(
        "{}.{}.fake-signature",
        encode(&json!({"alg": "none"})),
        encode(claims)
    )
}

/// A token answer as Codex's `auth.json` stores it.
pub fn auth_json(answer: &Value) -> Value {
    json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": answer["id_token"],
            "access_token": answer["access_token"],
            "refresh_token": answer["refresh_token"],
            "account_id": null,
        },
        "last_refresh": "2026-10-27T08:00:00Z",
    })
}

/// The running server.
pub struct FakeCodexAuth {
    /// `http://127.0.0.1:<port>`: the issuer (`AH_CODEX_AUTH_ISSUER`).
    pub base_url: String,
    state: Arc<Mutex<AuthState>>,
    handle: JoinHandle<()>,
}

impl FakeCodexAuth {
    /// Bind a loopback port and serve; logins are issued for
    /// `(account_id, user_id)` until [`Self::set_identity`] changes it.
    pub async fn start(account_id: &str, user_id: &str) -> Self {
        let state = Arc::new(Mutex::new(AuthState {
            account_id: account_id.to_string(),
            user_id: user_id.to_string(),
            approve_after_polls: 2,
            ..AuthState::default()
        }));
        let app = Router::new()
            .route("/api/accounts/deviceauth/usercode", post(usercode))
            .route("/api/accounts/deviceauth/token", post(device_token))
            .route("/oauth/token", post(oauth_token))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind the fake auth server");
        let base_url = format!("http://{}", listener.local_addr().expect("address"));
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve the fake auth server");
        });
        Self {
            base_url,
            state,
            handle,
        }
    }

    /// Issue the next logins for another ChatGPT account and user.
    pub fn set_identity(&self, account_id: &str, user_id: &str) {
        let mut state = self.state.lock().expect("lock");
        state.account_id = account_id.to_string();
        state.user_id = user_id.to_string();
    }

    /// Answer the user-code request `404`, as a server without the flow.
    pub fn disable_device_code(&self) {
        self.state.lock().expect("lock").device_code_disabled = true;
    }

    /// A sign-in made outside Agent Harbor (the agent's own `codex login`):
    /// a new family, in `auth.json` shape.
    pub fn new_login(&self) -> Value {
        let answer = self.state.lock().expect("lock").sign_in();
        auth_json(&answer)
    }

    /// Record `refresh` as the current refresh token of a token family
    /// signed in before the test (a login a device already stores), issued
    /// for `(account_id, user_id)`; its refreshes are answered and recorded.
    pub fn seed_family(&self, refresh: &str, account_id: &str, user_id: &str) {
        self.state.lock().expect("lock").families.push(Family {
            current: refresh.to_string(),
            retired: Vec::new(),
            revoked: false,
            account_id: account_id.to_string(),
            user_id: user_id.to_string(),
        });
    }

    /// How many requests started or continued a sign-in (user code, device
    /// token, authorization-code exchange).
    pub fn sign_in_requests(&self) -> usize {
        self.state.lock().expect("lock").sign_in_requests
    }

    /// Every family, in the order they were started.
    pub fn families(&self) -> Vec<Family> {
        self.state.lock().expect("lock").families.clone()
    }

    /// Every refresh token presented, with the index of its family.
    pub fn presented(&self) -> Vec<(usize, String)> {
        self.state.lock().expect("lock").presented.clone()
    }

    /// How many refreshes presented a retired token.
    pub fn reuse_detected(&self) -> usize {
        self.state.lock().expect("lock").reuse_detected
    }

    /// Stop serving.
    pub async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// The fields of a request body, JSON or form encoded.
fn fields(body: &Bytes) -> BTreeMap<String, String> {
    if let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(body) {
        return object
            .into_iter()
            .filter_map(|(key, value)| value.as_str().map(|text| (key, text.to_string())))
            .collect();
    }
    url::form_urlencoded::parse(body).into_owned().collect()
}

async fn usercode(State(state): State<Arc<Mutex<AuthState>>>, body: Bytes) -> Response {
    let mut state = state.lock().expect("lock");
    state.sign_in_requests += 1;
    if state.device_code_disabled {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    if fields(&body).get("client_id").is_none_or(String::is_empty) {
        return (StatusCode::BAD_REQUEST, "client_id").into_response();
    }
    let device_auth_id = state.next("device-auth");
    let user_code = format!("CODE-{:04}", state.counter);
    state.device_codes.insert(
        device_auth_id.clone(),
        DeviceCodeState {
            user_code: user_code.clone(),
            polls: 0,
            code: String::new(),
        },
    );
    Json(json!({
        "device_auth_id": device_auth_id,
        "user_code": user_code,
        "interval": "1",
    }))
    .into_response()
}

async fn device_token(State(state): State<Arc<Mutex<AuthState>>>, body: Bytes) -> Response {
    let fields = fields(&body);
    let mut state = state.lock().expect("lock");
    state.sign_in_requests += 1;
    let approve_after = state.approve_after_polls;
    let code = state.next("authorization-code");
    let Some(device) = fields
        .get("device_auth_id")
        .and_then(|id| state.device_codes.get_mut(id))
        .filter(|device| Some(&device.user_code) == fields.get("user_code"))
    else {
        return (StatusCode::NOT_FOUND, "unknown device code").into_response();
    };
    device.polls += 1;
    if device.polls < approve_after {
        return (StatusCode::FORBIDDEN, "pending").into_response();
    }
    if device.code.is_empty() {
        device.code = code;
    }
    let code = device.code.clone();
    let verifier = format!("verifier-for-{code}");
    state.codes.insert(code.clone(), verifier.clone());
    Json(json!({
        "authorization_code": code,
        "code_challenge": "challenge",
        "code_verifier": verifier,
    }))
    .into_response()
}

async fn oauth_token(State(state): State<Arc<Mutex<AuthState>>>, body: Bytes) -> Response {
    let fields = fields(&body);
    let mut state = state.lock().expect("lock");
    match fields.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            state.sign_in_requests += 1;
            let code = fields.get("code").cloned().unwrap_or_default();
            let Some(verifier) = state.codes.remove(&code) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "invalid_grant"})),
                )
                    .into_response();
            };
            if fields.get("code_verifier") != Some(&verifier)
                || !fields
                    .get("redirect_uri")
                    .is_some_and(|uri| uri.ends_with("/deviceauth/callback"))
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "invalid_grant"})),
                )
                    .into_response();
            }
            Json(state.sign_in()).into_response()
        }
        Some("refresh_token") => {
            let presented = fields.get("refresh_token").cloned().unwrap_or_default();
            let found = state.families.iter().position(|family| {
                family.current == presented || family.retired.contains(&presented)
            });
            let Some(index) = found else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "invalid_grant"})),
                )
                    .into_response();
            };
            state.presented.push((index, presented.clone()));
            if state.families[index].revoked || state.families[index].current != presented {
                state.families[index].revoked = true;
                state.reuse_detected += 1;
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": {"code": "refresh_token_reused"}})),
                )
                    .into_response();
            }
            let next = state.next("refresh-rotated");
            let family = &mut state.families[index];
            family.retired.push(std::mem::replace(&mut family.current, next));
            Json(state.answer(index)).into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "unsupported_grant_type"})),
        )
            .into_response(),
    }
}

/// Refresh `login` (Codex's `auth.json`) at `base_url` as the agent itself
/// does on a workstation, returning the login with the rotated tokens.
pub async fn refresh_as_the_agent(base_url: &str, login: &Value) -> Value {
    let refresh = login["tokens"]["refresh_token"].as_str().expect("a refresh token");
    let answer: Value = reqwest::Client::new()
        .post(format!("{base_url}/oauth/token"))
        .json(&json!({
            "client_id": "app_EMoamEEZ73f0CkXaXp7hrann",
            "grant_type": "refresh_token",
            "refresh_token": refresh,
        }))
        .send()
        .await
        .expect("refresh request")
        .json()
        .await
        .expect("refresh answer");
    let mut next = login.clone();
    next["tokens"]["refresh_token"] = answer["refresh_token"].clone();
    next["tokens"]["access_token"] = answer["access_token"].clone();
    next["tokens"]["id_token"] = answer["id_token"].clone();
    next
}

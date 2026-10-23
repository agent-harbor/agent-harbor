// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hard-credential **enrollment** pages of the mock relying party
//! (Credential-Automation **M17**,
//! `specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5).
//!
//! The M0/M3 mock could *verify* a factor (a TOTP code against a seed set over
//! the test API, an ES256 assertion against a public key registered over the
//! test API), but nothing in it let a factor be *established the way a real
//! provider establishes one*. These routes add that, behind a signed-in
//! account session:
//!
//! * `GET|POST /account/signin` — a username/password sign-in that sets the
//!   `ah_mock_session` cookie and continues to `next` (an `/account/…` path).
//!   With `next` pointing at the authenticator setup, the sign-in *enables
//!   TOTP* on its way in, as providers that prompt "protect your account"
//!   after a password sign-in do.
//! * `GET|POST /account/security/totp/setup` — the "set up an authenticator
//!   app" step: a fresh RFC 6238 seed is shown as an `otpauth://` URI
//!   ([Key Uri Format][kuf]) and as a grouped setup key; the step completes
//!   only when a code derived from that seed is submitted
//!   ([`crate::webauthn_rp::verify_totp`]). Completing it makes the seed the
//!   one the `/password/totp` sign-in step verifies against, so a later
//!   sign-in only succeeds with codes from the seed the setup showed.
//! * `GET /account/security/passkey` — the "add a passkey" page. Its button
//!   runs a real `navigator.credentials.create()` ([WebAuthn §5.1.3][create])
//!   against options from `POST /account/security/passkey/options`, and posts
//!   the result to `POST /account/security/passkey/register`, which verifies
//!   it like a relying party does at registration ([WebAuthn §7.1][reg]):
//!   `clientDataJSON` type / challenge / origin, the `rpIdHash` and UP flag of
//!   the authenticator data, that the attested credential id is the one
//!   presented, and that the public key is an ES256 SPKI. The public key is
//!   then registered in the shared [`crate::webauthn_rp::WebAuthnRp`], so the
//!   existing `/webauthn/assert-challenge` + `/webauthn/assert` endpoints
//!   verify later assertions against it. An attestation-enforcing provider
//!   ([`crate::ServerConfig::attestation_required`]) refuses the non-attested
//!   credential.
//! * `GET /api/account/enrollments` — the RP's view of what was enrolled
//!   (credential ids, whether TOTP is active), for test assertions. Never a
//!   seed or a key.
//!
//! The relying-party id is the request's host without its port (Chromium
//! accepts `localhost` as an RP id, not a bare IP), and the expected origin is
//! `http://<Host>`.
//!
//! [kuf]: https://github.com/google/google-authenticator/wiki/Key-Uri-Format
//! [create]: https://www.w3.org/TR/webauthn-3/#sctn-createCredential
//! [reg]: https://www.w3.org/TR/webauthn-3/#sctn-registering-a-new-credential

use std::collections::HashMap;

use axum::{
    Form, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use data_encoding::{BASE32_NOPAD, BASE64URL_NOPAD};
use p256::pkcs8::DecodePublicKey;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{AppState, page};

/// The session cookie the account pages set and require.
pub const SESSION_COOKIE: &str = "ah_mock_session";

/// COSE algorithm identifier of ES256 (ECDSA P-256 with SHA-256),
/// [RFC 9053 §2.1](https://www.rfc-editor.org/rfc/rfc9053#section-2.1).
const COSE_ALG_ES256: i64 = -7;

/// Authenticator-data flags ([WebAuthn §6.1](https://www.w3.org/TR/webauthn-3/#authdata-flags)).
const FLAG_USER_PRESENT: u8 = 0x01;
const FLAG_ATTESTED_CREDENTIAL_DATA: u8 = 0x40;

/// A passkey registration the options endpoint started and the register
/// endpoint finishes.
#[derive(Debug, Clone)]
struct PendingRegistration {
    challenge: Vec<u8>,
    rp_id: String,
    origin: String,
}

/// The enrollment state of the mock relying party.
#[derive(Debug, Default)]
pub struct EnrollmentState {
    /// session token -> signed-in username.
    sessions: HashMap<String, String>,
    /// session token -> the seed its authenticator setup is showing.
    pending_totp: HashMap<String, String>,
    /// session token -> the passkey registration it started.
    pending_passkey: HashMap<String, PendingRegistration>,
    /// Credential ids (base64url) registered through the passkey page.
    registered_passkeys: Vec<String>,
    /// How many authenticator setups completed.
    totp_setups_completed: u64,
}

impl AppState {
    /// Run a closure with mutable access to the enrollment state.
    fn with_enrollment<R>(&self, f: impl FnOnce(&mut EnrollmentState) -> R) -> R {
        let mut inner = self.inner.lock().expect("state lock");
        f(&mut inner.enrollment)
    }
}

/// The enrollment routes (merged into [`crate::build_router`]).
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/account/signin", get(signin_page).post(signin_submit))
        .route(
            "/account/security/totp/setup",
            get(totp_setup_page).post(totp_setup_submit),
        )
        .route("/account/security/passkey", get(passkey_page))
        .route("/account/security/passkey/options", post(passkey_options))
        .route("/account/security/passkey/register", post(passkey_register))
        .route("/api/account/enrollments", get(enrollments))
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

fn session_token(headers: &HeaderMap) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|pair| {
        let (name, value) = pair.trim().split_once('=')?;
        (name == SESSION_COOKIE).then(|| value.to_string())
    })
}

/// The signed-in session of the request: `(token, username)`.
pub(crate) fn session(state: &AppState, headers: &HeaderMap) -> Option<(String, String)> {
    let token = session_token(headers)?;
    let user = state.with_enrollment(|e| e.sessions.get(&token).cloned())?;
    Some((token, user))
}

fn redirect_to_signin(next: &str) -> Response {
    Redirect::to(&format!("/account/signin?next={}", url_escape(next))).into_response()
}

/// Percent-encode everything but unreserved characters (RFC 3986 §2.3).
fn url_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Escape text for an HTML attribute or element body.
fn html_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// `next` must stay on the account pages (no open redirect).
fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(next) if next.starts_with("/account/") && !next.contains("//") => next.to_string(),
        _ => "/account/security/passkey".to_string(),
    }
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut bytes);
    bytes
}

#[derive(Debug, Deserialize)]
struct NextQuery {
    #[serde(default)]
    next: Option<String>,
}

async fn signin_page(Query(q): Query<NextQuery>) -> Response {
    let next = html_escape(&safe_next(q.next.as_deref()));
    page(
        "account sign in",
        &format!(
            "<h1 data-testid=\"signin-title\">Sign in to your account</h1>\
             <form method=\"post\" action=\"/account/signin\">\
             <input type=\"hidden\" name=\"next\" value=\"{next}\">\
             <label>Email <input data-testid=\"username\" name=\"username\" type=\"text\"></label>\
             <label>Password <input data-testid=\"password\" name=\"password\" type=\"password\"></label>\
             <button data-testid=\"submit\" type=\"submit\">Sign in</button></form>"
        ),
    )
    .into_response()
}

#[derive(Debug, Deserialize)]
struct SigninForm {
    #[serde(default)]
    username: String,
    // Accepted to validate the form shape; the mock authenticates nobody.
    #[serde(default)]
    #[allow(dead_code)]
    password: String,
    #[serde(default)]
    next: Option<String>,
}

async fn signin_submit(State(state): State<AppState>, Form(form): Form<SigninForm>) -> Response {
    if state.config().failure || form.username.trim().is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            page(
                "account sign in",
                "<h1 data-testid=\"signin-error\">Invalid credentials</h1>",
            ),
        )
            .into_response();
    }
    let token = BASE64URL_NOPAD.encode(&random_bytes::<18>());
    state.with_enrollment(|e| e.sessions.insert(token.clone(), form.username.trim().to_string()));
    let mut response = Redirect::to(&safe_next(form.next.as_deref())).into_response();
    // A persistent cookie, as providers set for a "stay signed in" login: the
    // session survives the login window closing, so the enrollment browser
    // opened over the same profile afterwards is still signed in.
    if let Ok(cookie) =
        format!("{SESSION_COOKIE}={token}; Path=/; Max-Age=3600; HttpOnly; SameSite=Lax").parse()
    {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

// ---------------------------------------------------------------------------
// Authenticator-app (TOTP) setup
// ---------------------------------------------------------------------------

/// Group a Base32 key in blocks of four, as providers display setup keys.
fn grouped(key: &str) -> String {
    key.as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

const TOTP_SETUP_PATH: &str = "/account/security/totp/setup";

async fn totp_setup_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some((token, user)) = session(&state, &headers) else {
        return redirect_to_signin(TOTP_SETUP_PATH);
    };
    // A fresh 160-bit seed (RFC 4226 §4 recommends 160 bits) per showing.
    let seed = BASE32_NOPAD.encode(&random_bytes::<20>());
    state.with_enrollment(|e| e.pending_totp.insert(token, seed.clone()));
    let label = url_escape(&format!("AH Mock:{user}"));
    let uri = format!(
        "otpauth://totp/{label}?secret={seed}&issuer=AH%20Mock&algorithm=SHA1&digits=6&period=30"
    );
    page(
        "set up authenticator",
        &format!(
            "<h1 data-testid=\"totp-setup-title\">Set up an authenticator app</h1>\
             <p>Scan the code with your authenticator app, or enter the setup key.</p>\
             <a data-testid=\"totp-setup-uri\" href=\"{uri}\">Open in authenticator app</a>\
             <p>Setup key: <code data-testid=\"totp-setup-key\">{key}</code></p>\
             <form method=\"post\" action=\"{TOTP_SETUP_PATH}\">\
             <label>Code from the app <input data-testid=\"totp-setup-code\" name=\"code\" \
             type=\"text\" autocomplete=\"one-time-code\"></label>\
             <button data-testid=\"totp-setup-submit\" type=\"submit\">Verify and turn on</button>\
             </form>",
            uri = html_escape(&uri),
            key = grouped(&seed),
        ),
    )
    .into_response()
}

#[derive(Debug, Deserialize)]
struct CodeForm {
    #[serde(default)]
    code: String,
}

async fn totp_setup_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CodeForm>,
) -> Response {
    let Some((token, _user)) = session(&state, &headers) else {
        return redirect_to_signin(TOTP_SETUP_PATH);
    };
    let Some(seed) = state.with_enrollment(|e| e.pending_totp.get(&token).cloned()) else {
        return (
            StatusCode::CONFLICT,
            page(
                "set up authenticator",
                "<h1 data-testid=\"totp-setup-error\">No authenticator setup in progress</h1>",
            ),
        )
            .into_response();
    };
    let now = chrono::Utc::now().timestamp();
    if !crate::webauthn_rp::verify_totp(&seed, &form.code, now) {
        return (
            StatusCode::BAD_REQUEST,
            page(
                "set up authenticator",
                "<h1 data-testid=\"totp-setup-error\">That code is not valid</h1>",
            ),
        )
            .into_response();
    }
    state.with_enrollment(|e| {
        e.pending_totp.remove(&token);
        e.totp_setups_completed += 1;
    });
    // The account's second factor is now this seed: the `/password/totp`
    // sign-in step verifies against it from here on.
    state.set_totp_secret(Some(seed));
    page(
        "authenticator added",
        "<h1 data-testid=\"totp-setup-done\">Authenticator app turned on</h1>",
    )
    .into_response()
}

// ---------------------------------------------------------------------------
// Passkey registration
// ---------------------------------------------------------------------------

const PASSKEY_PATH: &str = "/account/security/passkey";

/// `(rp_id, origin)` of the request: the host without its port, and
/// `http://<Host>`.
fn rp_of(headers: &HeaderMap) -> Option<(String, String)> {
    let host = headers.get(header::HOST)?.to_str().ok()?.trim().to_string();
    if host.is_empty() {
        return None;
    }
    let rp_id = match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name.to_string(),
        _ => host.clone(),
    };
    Some((rp_id, format!("http://{host}")))
}

async fn passkey_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if session(&state, &headers).is_none() {
        return redirect_to_signin(PASSKEY_PATH);
    }
    page("passkeys", PASSKEY_PAGE_BODY).into_response()
}

/// The "add a passkey" page. The button runs the real WebAuthn registration
/// ceremony and reports the outcome in `passkey-status` /
/// `passkey-added` / `passkey-error`.
const PASSKEY_PAGE_BODY: &str = r#"<h1 data-testid="passkey-title">Passkeys</h1>
<p>Add a passkey to sign in without a password.</p>
<button data-testid="add-passkey" type="button" onclick="addPasskey()">Add a passkey</button>
<div data-testid="passkey-status">idle</div>
<script>
function b64urlToBytes(s) {
  s = s.replace(/-/g, '+').replace(/_/g, '/');
  while (s.length % 4) s += '=';
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}
function bytesToB64url(buf) {
  const bytes = new Uint8Array(buf);
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}
function setStatus(t) { document.querySelector('[data-testid=passkey-status]').textContent = t; }
function report(testid, text) {
  const el = document.createElement('h2');
  el.setAttribute('data-testid', testid);
  el.textContent = text;
  document.body.appendChild(el);
}
async function addPasskey() {
  try {
    setStatus('requesting-options');
    const optResp = await fetch('/account/security/passkey/options', { method: 'POST' });
    if (!optResp.ok) { report('passkey-error', 'options refused: ' + optResp.status); return; }
    const opts = await optResp.json();
    setStatus('creating');
    const cred = await navigator.credentials.create({
      publicKey: {
        rp: { id: opts.rp_id, name: 'AH Mock' },
        user: { id: b64urlToBytes(opts.user_id), name: opts.user_name, displayName: opts.user_name },
        challenge: b64urlToBytes(opts.challenge),
        pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
        authenticatorSelection: { residentKey: 'preferred', userVerification: 'preferred' },
        attestation: 'none',
        timeout: 60000,
      },
    });
    const r = cred.response;
    setStatus('registering');
    const regResp = await fetch('/account/security/passkey/register', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        credentialId: bytesToB64url(cred.rawId),
        clientDataJSON: bytesToB64url(r.clientDataJSON),
        authenticatorData: bytesToB64url(r.getAuthenticatorData()),
        publicKey: bytesToB64url(r.getPublicKey()),
        publicKeyAlgorithm: r.getPublicKeyAlgorithm(),
      }),
    });
    const body = await regResp.json();
    if (regResp.ok) {
      setStatus('done');
      report('passkey-added', 'Passkey added');
    } else {
      setStatus('refused');
      report('passkey-error', 'registration refused: ' + (body.error || regResp.status));
    }
  } catch (e) {
    setStatus('failed');
    report('passkey-error', 'ceremony error: ' + e);
  }
}
</script>"#;

fn json_error(status: StatusCode, error: &str, detail: impl Into<String>) -> Response {
    (
        status,
        Json(serde_json::json!({ "error": error, "detail": detail.into() })),
    )
        .into_response()
}

async fn passkey_options(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some((token, user)) = session(&state, &headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "not_signed_in", "sign in first");
    };
    let Some((rp_id, origin)) = rp_of(&headers) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "no_host",
            "the request has no Host",
        );
    };
    let challenge = random_bytes::<32>().to_vec();
    let user_id = Sha256::digest(user.as_bytes());
    let challenge_b64 = BASE64URL_NOPAD.encode(&challenge);
    state.with_enrollment(|e| {
        e.pending_passkey.insert(
            token,
            PendingRegistration {
                challenge,
                rp_id: rp_id.clone(),
                origin,
            },
        )
    });
    Json(serde_json::json!({
        "rp_id": rp_id,
        "challenge": challenge_b64,
        "user_id": BASE64URL_NOPAD.encode(&user_id[..16]),
        "user_name": user,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistrationResponse {
    credential_id: String,
    #[serde(rename = "clientDataJSON")]
    client_data_json: String,
    authenticator_data: String,
    public_key: String,
    public_key_algorithm: i64,
}

/// Verify a registration response against the pending registration
/// ([WebAuthn §7.1](https://www.w3.org/TR/webauthn-3/#sctn-registering-a-new-credential),
/// the steps that apply to `attestation: "none"`), returning the credential
/// id and the SEC1-uncompressed public key.
fn verify_registration(
    pending: &PendingRegistration,
    response: &RegistrationResponse,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let decode = |what: &str, s: &str| {
        BASE64URL_NOPAD.decode(s.as_bytes()).map_err(|e| format!("{what} b64url: {e}"))
    };
    let credential_id = decode("credentialId", &response.credential_id)?;
    let client_data_json = decode("clientDataJSON", &response.client_data_json)?;
    let authenticator_data = decode("authenticatorData", &response.authenticator_data)?;
    let spki = decode("publicKey", &response.public_key)?;

    // Steps 5-10: clientDataJSON type / challenge / origin.
    let client_data: serde_json::Value =
        serde_json::from_slice(&client_data_json).map_err(|e| format!("clientData JSON: {e}"))?;
    if client_data["type"] != "webauthn.create" {
        return Err("clientData.type != webauthn.create".into());
    }
    if client_data["challenge"].as_str()
        != Some(BASE64URL_NOPAD.encode(&pending.challenge).as_str())
    {
        return Err("challenge mismatch".into());
    }
    if client_data["origin"].as_str() != Some(pending.origin.as_str()) {
        return Err(format!(
            "origin mismatch (want {}, got {:?})",
            pending.origin,
            client_data["origin"].as_str()
        ));
    }

    // Steps 13-15: rpIdHash and the UP flag; attested credential data present.
    // authenticatorData = rpIdHash (32) || flags (1) || signCount (4) ||
    //   aaguid (16) || credentialIdLength (2) || credentialId || publicKey (COSE)
    // (WebAuthn §6.1, §6.5.2).
    if authenticator_data.len() < 55 {
        return Err("authenticatorData too short for attested credential data".into());
    }
    if authenticator_data[..32] != Sha256::digest(pending.rp_id.as_bytes())[..] {
        return Err("rpIdHash mismatch".into());
    }
    let flags = authenticator_data[32];
    if flags & FLAG_USER_PRESENT == 0 {
        return Err("User Present flag not set".into());
    }
    if flags & FLAG_ATTESTED_CREDENTIAL_DATA == 0 {
        return Err("no attested credential data".into());
    }
    let id_len = usize::from(u16::from_be_bytes([
        authenticator_data[53],
        authenticator_data[54],
    ]));
    let attested_id = authenticator_data
        .get(55..55 + id_len)
        .ok_or("authenticatorData truncated in the credential id")?;
    if attested_id != credential_id.as_slice() {
        return Err("the attested credential id is not the presented one".into());
    }

    // Step 16: the algorithm is one the RP asked for (ES256 only), and the key
    // parses as a P-256 SubjectPublicKeyInfo.
    if response.public_key_algorithm != COSE_ALG_ES256 {
        return Err(format!(
            "unsupported public key algorithm {}",
            response.public_key_algorithm
        ));
    }
    let public_key = p256::PublicKey::from_public_key_der(&spki)
        .map_err(|e| format!("public key is not a P-256 SPKI: {e}"))?;
    let sec1 = p256::elliptic_curve::sec1::ToEncodedPoint::to_encoded_point(&public_key, false)
        .as_bytes()
        .to_vec();
    Ok((credential_id, sec1))
}

async fn passkey_register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(response): Json<RegistrationResponse>,
) -> Response {
    let Some((token, _user)) = session(&state, &headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "not_signed_in", "sign in first");
    };
    // The challenge is single-use whatever the outcome.
    let Some(pending) = state.with_enrollment(|e| e.pending_passkey.remove(&token)) else {
        return json_error(
            StatusCode::CONFLICT,
            "no_registration",
            "no passkey registration in progress",
        );
    };
    // Attestation is a registration-time property: an attestation-enforcing
    // provider refuses the non-attested software credential outright.
    if state.config().attestation_required {
        return json_error(
            StatusCode::FORBIDDEN,
            "attestation_required",
            "this provider rejects non-attested passkeys",
        );
    }
    match verify_registration(&pending, &response) {
        Ok((credential_id, public_key_sec1)) => {
            let credential_id_b64 = BASE64URL_NOPAD.encode(&credential_id);
            state.with_webauthn(|rp| {
                rp.register(
                    credential_id_b64.clone(),
                    public_key_sec1,
                    pending.rp_id.clone(),
                    pending.origin.clone(),
                )
            });
            state.with_enrollment(|e| e.registered_passkeys.push(credential_id_b64.clone()));
            Json(serde_json::json!({ "registered": credential_id_b64 })).into_response()
        }
        Err(reason) => json_error(StatusCode::BAD_REQUEST, "registration_rejected", reason),
    }
}

async fn enrollments(State(state): State<AppState>) -> Json<serde_json::Value> {
    let (passkeys, setups) =
        state.with_enrollment(|e| (e.registered_passkeys.clone(), e.totp_setups_completed));
    Json(serde_json::json!({
        "passkeys": passkeys,
        "totp_active": state.totp_secret().is_some(),
        "totp_setups_completed": setups,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_next_refuses_off_site_targets() {
        assert_eq!(
            safe_next(Some("/account/security/totp/setup")),
            "/account/security/totp/setup"
        );
        assert_eq!(safe_next(Some("https://evil.example.test/")), PASSKEY_PATH);
        assert_eq!(safe_next(Some("/account//evil.example.test")), PASSKEY_PATH);
        assert_eq!(safe_next(None), PASSKEY_PATH);
    }

    #[test]
    fn rp_of_strips_the_port() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "localhost:4321".parse().unwrap());
        assert_eq!(
            rp_of(&headers),
            Some(("localhost".to_string(), "http://localhost:4321".to_string()))
        );
    }

    #[test]
    fn grouped_key_splits_in_fours() {
        assert_eq!(grouped("ABCDEFGHIJ"), "ABCD EFGH IJ");
    }
}

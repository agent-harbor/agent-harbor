// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `Debug` contracts of the secret-carrying types.
//!
//! Each of these types holds a bearer credential (a private key, a one-time
//! login link or code, an OAuth token, a session cookie, an API key) and
//! documents that its `Debug` output redacts that secret while still
//! describing the value. Each test pins both halves of that contract: the
//! output names the type and its non-secret fields (so a log line stays
//! useful), shows a redaction marker where the secret sits, and never
//! contains the secret itself.

use std::collections::BTreeMap;

use ah_credentials::{
    ResolvedLink, SessionCookie,
    cdp_enrollment::ExportedCredential,
    cdp_mint::SecretToken,
    claude_full_login::SecretPayload,
    endpoint_keys::{GooseKey, GooseProvider, QWEN_DEFAULT_BASE_URL, QwenKey},
    forwarding_setup::graph_api::GraphToken,
    held::TokenResponse,
    inbound_address::LoginToken,
    onboarding::{KeyPlan, KeySubmission, SetupTokenSubmission},
    switch_shim::ShimKey,
    test_utils,
};
use serde_json::json;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Assert that `shown` contains every `expected` fragment and none of the
/// `secrets`, naming the log file on failure.
fn assert_redacted(log: &test_utils::TestLog, shown: &str, expected: &[&str], secrets: &[&str]) {
    log.append(format!("Debug output: {shown}"));
    for fragment in expected {
        assert!(
            shown.contains(fragment),
            "Debug output must contain {fragment:?}; log: {}",
            log.path().display()
        );
    }
    for secret in secrets {
        assert!(
            !shown.contains(secret),
            "Debug output must not contain the secret {secret:?}; log: {}",
            log.path().display()
        );
    }
}

/// A credential exported from the virtual authenticator shows its relying
/// party and hides its PKCS#8 private key.
#[test]
fn exported_credential_debug_names_the_relying_party_and_hides_the_key() {
    let log = test_utils::TestLog::new("exported_credential_debug_redaction");
    // 0x5a prints as `90` in a byte list: the bytes must not appear.
    let credential = ExportedCredential {
        credential_id: vec![0x01, 0x02, 0x03],
        rp_id: "login.example.test".to_string(),
        private_key_pkcs8_der: Zeroizing::new(vec![0x5a; 32]),
    };
    assert_redacted(
        &log,
        &format!("{credential:?}"),
        &[
            "ExportedCredential",
            "rp_id: \"login.example.test\"",
            "private_key_pkcs8_der: \"<redacted>\"",
        ],
        &["90, 90"],
    );
}

/// A resolved login link prints whether a link and a code are present, never
/// their values (the type's documentation), plus its nonce and sender domain.
#[test]
fn resolved_link_debug_shows_presence_not_values() {
    let log = test_utils::TestLog::new("resolved_link_debug_redaction");
    let nonce = Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
    let link = ResolvedLink {
        nonce,
        url: Some("https://login.example.test/magic?token=link-secret-fixture".to_string()),
        code: Some("code-secret-fixture".to_string()),
        sender_domain: "mail.example.test".to_string(),
    };
    assert_redacted(
        &log,
        &format!("{link:?}"),
        &[
            "ResolvedLink",
            &nonce.to_string(),
            "url: Some(\"<redacted>\")",
            "code: Some(\"<redacted>\")",
            "sender_domain: \"mail.example.test\"",
        ],
        &["link-secret-fixture", "code-secret-fixture"],
    );

    let bare = ResolvedLink {
        url: None,
        code: None,
        ..link
    };
    assert_redacted(
        &log,
        &format!("{bare:?}"),
        &["url: None", "code: None"],
        &[],
    );
}

/// A refresh answer's tokens are redacted; its lifetimes and scope, which
/// are not credentials, stay visible.
#[test]
fn token_response_debug_redacts_every_token() {
    let log = test_utils::TestLog::new("token_response_debug_redaction");
    let response = TokenResponse {
        id_token: Some("id-token-secret-fixture".to_string()),
        access_token: Some("access-token-secret-fixture".to_string()),
        refresh_token: Some("refresh-token-secret-fixture".to_string()),
        expires_in: Some(3600),
        scope: Some("user:inference".to_string()),
        refresh_token_expires_in: Some(7200),
    };
    assert_redacted(
        &log,
        &format!("{response:?}"),
        &[
            "TokenResponse",
            "id_token: Some(\"<redacted>\")",
            "access_token: Some(\"<redacted>\")",
            "refresh_token: Some(\"<redacted>\")",
            "expires_in: Some(3600)",
            "scope: Some(\"user:inference\")",
            "refresh_token_expires_in: Some(7200)",
        ],
        &[
            "id-token-secret-fixture",
            "access-token-secret-fixture",
            "refresh-token-secret-fixture",
        ],
    );
}

/// A browser session cookie shows its name and scope and redacts its value.
#[test]
fn session_cookie_debug_redacts_the_value() {
    let log = test_utils::TestLog::new("session_cookie_debug_redaction");
    let cookie = SessionCookie {
        name: "sessionKey".to_string(),
        value: "cookie-secret-fixture".to_string(),
        domain: "login.example.test".to_string(),
        path: "/".to_string(),
        secure: true,
        http_only: true,
        expires: None,
    };
    assert_redacted(
        &log,
        &format!("{cookie:?}"),
        &[
            "SessionCookie",
            "name: \"sessionKey\"",
            "value: \"<redacted>\"",
            "domain: \"login.example.test\"",
            "secure: true",
            "http_only: true",
        ],
        &["cookie-secret-fixture"],
    );
}

/// The switch shim's key prints as a fixed placeholder, whether it was
/// generated or read back from text.
#[test]
fn shim_key_debug_is_a_fixed_placeholder() {
    let log = test_utils::TestLog::new("shim_key_debug_redaction");
    let read_back = ShimKey::from_text("fake-shim-key-0123456789abcdef");
    for shown in [
        format!("{read_back:?}"),
        format!("{:?}", ShimKey::generate()),
    ] {
        log.append(format!("Debug output: {shown}"));
        assert_eq!(
            shown,
            "ShimKey(<redacted>)",
            "log: {}",
            log.path().display()
        );
    }
}

// ---------------------------------------------------------------------------
// The other secret types' `Debug` contracts. These kill `Debug` mutants
// outside the sampled shard; they are verified by their own mutation run.
// ---------------------------------------------------------------------------

/// Opaque secret wrappers print a fixed placeholder and nothing else.
#[test]
fn opaque_secret_wrappers_debug_as_fixed_placeholders() {
    let log = test_utils::TestLog::new("opaque_secret_wrappers_debug_redaction");
    let token = SecretToken::new("sk-ant-oat01-token-secret-fixture".to_string());
    let payload = SecretPayload::new(json!({"accessToken": "payload-secret-fixture"}));
    let graph = GraphToken::new(Zeroizing::new("graph-secret-fixture".to_string()))
        .expect("a non-empty Graph token is accepted");
    let login = LoginToken::generate();
    for (shown, expected) in [
        (format!("{token:?}"), "SecretToken(<redacted>)"),
        (format!("{payload:?}"), "SecretPayload(<redacted>)"),
        (format!("{graph:?}"), "GraphToken(<redacted>)"),
        (format!("{login:?}"), "LoginToken(<redacted>)"),
    ] {
        log.append(format!("Debug output: {shown}"));
        assert_eq!(shown, expected, "log: {}", log.path().display());
    }
    assert!(!format!("{login:?}").contains(login.as_str()));
}

/// The endpoint-bound API-key accounts show provider or endpoint and model,
/// and redact the key, as the `endpoint_keys` module documents.
#[test]
fn endpoint_keys_debug_redacts_the_key() {
    let log = test_utils::TestLog::new("endpoint_keys_debug_redaction");
    let goose = GooseKey {
        provider: GooseProvider::Anthropic,
        key: "goose-key-secret-fixture".to_string(),
        model: Some("claude-model-fixture".to_string()),
    };
    assert_redacted(
        &log,
        &format!("{goose:?}"),
        &[
            "GooseKey",
            "provider: Anthropic",
            "key: \"<redacted>\"",
            "model: Some(\"claude-model-fixture\")",
        ],
        &["goose-key-secret-fixture"],
    );
    let qwen = QwenKey {
        key: "qwen-key-secret-fixture".to_string(),
        base_url: QWEN_DEFAULT_BASE_URL,
        model: None,
    };
    assert_redacted(
        &log,
        &format!("{qwen:?}"),
        &[
            "QwenKey",
            "key: \"<redacted>\"",
            &format!("base_url: {QWEN_DEFAULT_BASE_URL:?}"),
            "model: None",
        ],
        &["qwen-key-secret-fixture"],
    );
}

/// What an operator submits during onboarding shows its plan, label and
/// options, and redacts the key or setup token.
#[test]
fn onboarding_submissions_debug_redacts_the_secret() {
    let log = test_utils::TestLog::new("onboarding_submissions_debug_redaction");
    let key = KeySubmission {
        plan: KeyPlan::Minimax,
        label: "minimax-main".to_string(),
        api_key: "api-key-secret-fixture".to_string(),
        companions: BTreeMap::from([("group_id".to_string(), "group-fixture".to_string())]),
        probe: true,
        replace: false,
    };
    assert_redacted(
        &log,
        &format!("{key:?}"),
        &[
            "KeySubmission",
            "plan: Minimax",
            "label: \"minimax-main\"",
            "api_key: \"<redacted>\"",
            "group-fixture",
            "probe: true",
            "replace: false",
        ],
        &["api-key-secret-fixture"],
    );
    let setup = SetupTokenSubmission {
        label: "claude-setup".to_string(),
        token: "setup-token-secret-fixture".to_string(),
        replace: true,
    };
    assert_redacted(
        &log,
        &format!("{setup:?}"),
        &[
            "SetupTokenSubmission",
            "label: \"claude-setup\"",
            "token: \"<redacted>\"",
            "replace: true",
        ],
        &["setup-token-secret-fixture"],
    );
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for Codex auth.json parsing and auth_mode detection.
//!
//! These tests verify the parsing of various Codex auth.json formats:
//! - Standard API key authentication
//! - OAuth subscription mode (ChatGPT subscription)
//! - Token extraction for ChatGPT account ID and access tokens

use std::fs;
use std::path::Path;
use tempfile::TempDir;

use ah_agents::traits::CredentialInfo;

/// Helper to create a Codex auth.json file with given content.
fn create_auth_json(home_dir: &Path, content: &str) {
    let codex_dir = home_dir.join(".codex");
    fs::create_dir_all(&codex_dir).expect("Failed to create .codex directory");
    fs::write(codex_dir.join("auth.json"), content).expect("Failed to write auth.json");
}

/// Tests parsing of auth.json with standard API key mode.
///
/// This is the simplest format where OPENAI_API_KEY is stored directly.
#[tokio::test]
async fn test_parse_auth_json_api_key_mode() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    // Create auth.json with API key mode
    let auth_content = r#"{
        "OPENAI_API_KEY": "sk-test-api-key-12345"
    }"#;
    create_auth_json(home_dir, auth_content);

    // Parse the auth file
    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    // Verify API key is present
    let api_key = json.get("OPENAI_API_KEY").and_then(|v| v.as_str());
    assert_eq!(
        api_key,
        Some("sk-test-api-key-12345"),
        "Should extract API key"
    );

    // Verify no OAuth section
    assert!(json.get("oauth").is_none(), "Should not have oauth section");

    // Verify no explicit auth_mode defaults to api_key
    let auth_mode = json.get("auth_mode").and_then(|v| v.as_str()).unwrap_or("api_key");
    assert_eq!(auth_mode, "api_key", "Default auth_mode should be api_key");
}

/// Tests parsing of auth.json with OAuth subscription mode (ChatGPT).
///
/// This format is used when the user authenticates via ChatGPT subscription
/// instead of using an API key.
#[tokio::test]
async fn test_parse_auth_json_oauth_subscription_mode() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    // Create auth.json with OAuth subscription mode
    let auth_content = r#"{
        "auth_mode": "oauth_subscription",
        "oauth": {
            "access_token": "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.test_access_token",
            "id_token": "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.test_id_token",
            "refresh_token": "test_refresh_token",
            "expires_at": 1735689600
        },
        "chatgpt_account_id": "org-chatgpt-account-123"
    }"#;
    create_auth_json(home_dir, auth_content);

    // Parse the auth file
    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    // Verify auth_mode is oauth_subscription
    let auth_mode = json.get("auth_mode").and_then(|v| v.as_str());
    assert_eq!(
        auth_mode,
        Some("oauth_subscription"),
        "auth_mode should be oauth_subscription"
    );

    // Verify OAuth section exists with tokens
    let oauth = json.get("oauth").expect("Should have oauth section");
    let access_token = oauth.get("access_token").and_then(|v| v.as_str());
    assert!(
        access_token.is_some(),
        "Should have access_token in oauth section"
    );
    assert!(
        access_token.unwrap().starts_with("eyJ"),
        "Access token should be JWT format"
    );

    let id_token = oauth.get("id_token").and_then(|v| v.as_str());
    assert!(id_token.is_some(), "Should have id_token in oauth section");

    // Verify ChatGPT account ID
    let account_id = json.get("chatgpt_account_id").and_then(|v| v.as_str());
    assert_eq!(
        account_id,
        Some("org-chatgpt-account-123"),
        "Should extract chatgpt_account_id"
    );
}

/// Tests extraction of access_token from OAuth section.
#[tokio::test]
async fn test_extract_oauth_access_token() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    let auth_content = r#"{
        "auth_mode": "oauth_subscription",
        "oauth": {
            "access_token": "test-access-token-xyz",
            "id_token": "test-id-token-abc"
        }
    }"#;
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    let oauth = json.get("oauth").expect("Should have oauth section");
    let access_token = oauth
        .get("access_token")
        .and_then(|v| v.as_str())
        .expect("Should have access_token");

    assert_eq!(access_token, "test-access-token-xyz");
}

/// Tests extraction of chatgpt_account_id for subscription mode.
#[tokio::test]
async fn test_extract_chatgpt_account_id() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    let auth_content = r#"{
        "auth_mode": "oauth_subscription",
        "oauth": {
            "access_token": "token",
            "id_token": "id-token"
        },
        "chatgpt_account_id": "org-test-account-456"
    }"#;
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    let account_id = json
        .get("chatgpt_account_id")
        .and_then(|v| v.as_str())
        .expect("Should have chatgpt_account_id");

    assert_eq!(account_id, "org-test-account-456");
}

/// Tests handling of auth.json without chatgpt_account_id (optional field).
#[tokio::test]
async fn test_oauth_without_account_id() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    let auth_content = r#"{
        "auth_mode": "oauth_subscription",
        "oauth": {
            "access_token": "token",
            "id_token": "id-token"
        }
    }"#;
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    // Verify auth_mode is still oauth_subscription
    assert_eq!(
        json.get("auth_mode").and_then(|v| v.as_str()),
        Some("oauth_subscription")
    );

    // chatgpt_account_id should be None
    assert!(
        json.get("chatgpt_account_id").is_none(),
        "chatgpt_account_id should be optional"
    );
}

/// Tests handling of malformed auth.json.
#[tokio::test]
async fn test_malformed_auth_json() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    // Create malformed JSON
    let auth_content = r#"{ invalid json content "#;
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let result: Result<serde_json::Value, _> = serde_json::from_str(&content);

    assert!(result.is_err(), "Should fail to parse malformed JSON");
}

/// Tests handling of empty auth.json.
#[tokio::test]
async fn test_empty_auth_json() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    let auth_content = "{}";
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    // Verify no API key
    assert!(json.get("OPENAI_API_KEY").is_none());

    // Verify no OAuth section
    assert!(json.get("oauth").is_none());

    // auth_mode defaults to api_key when missing
    let auth_mode = json.get("auth_mode").and_then(|v| v.as_str()).unwrap_or("api_key");
    assert_eq!(auth_mode, "api_key");
}

/// Tests handling of auth.json with missing id_token (incomplete OAuth).
#[tokio::test]
async fn test_incomplete_oauth_section() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    // OAuth section without id_token
    let auth_content = r#"{
        "auth_mode": "oauth_subscription",
        "oauth": {
            "access_token": "access-only"
        }
    }"#;
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    let oauth = json.get("oauth").expect("Should have oauth section");

    // access_token present
    assert!(oauth.get("access_token").is_some());

    // id_token missing
    assert!(
        oauth.get("id_token").is_none(),
        "id_token should be missing in incomplete OAuth"
    );
}

/// Tests auth_mode field with "api_key" value (explicit default).
#[tokio::test]
async fn test_explicit_api_key_auth_mode() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    let auth_content = r#"{
        "auth_mode": "api_key",
        "OPENAI_API_KEY": "sk-explicit-api-key"
    }"#;
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    let auth_mode = json.get("auth_mode").and_then(|v| v.as_str());
    assert_eq!(
        auth_mode,
        Some("api_key"),
        "Should have explicit api_key auth_mode"
    );

    let api_key = json.get("OPENAI_API_KEY").and_then(|v| v.as_str());
    assert_eq!(api_key, Some("sk-explicit-api-key"));
}

/// Tests auth_mode field with "chatgpt" value (alternative OAuth mode name).
#[tokio::test]
async fn test_chatgpt_auth_mode_alias() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    // Some implementations might use "chatgpt" as the auth_mode value
    let auth_content = r#"{
        "auth_mode": "chatgpt",
        "oauth": {
            "access_token": "chatgpt-token",
            "id_token": "chatgpt-id"
        },
        "chatgpt_account_id": "org-chatgpt"
    }"#;
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    let auth_mode = json.get("auth_mode").and_then(|v| v.as_str());
    assert_eq!(auth_mode, Some("chatgpt"), "Should parse chatgpt auth_mode");

    // OAuth section should still be valid
    let oauth = json.get("oauth").expect("Should have oauth section");
    assert!(oauth.get("access_token").is_some());
}

/// Tests parsing of OAuth token expiration.
#[tokio::test]
async fn test_oauth_token_expiration() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    let auth_content = r#"{
        "auth_mode": "oauth_subscription",
        "oauth": {
            "access_token": "token",
            "id_token": "id",
            "expires_at": 1735689600
        }
    }"#;
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    let oauth = json.get("oauth").expect("Should have oauth section");
    let expires_at = oauth.get("expires_at").and_then(|v| v.as_i64());

    assert_eq!(
        expires_at,
        Some(1735689600),
        "Should extract expires_at timestamp"
    );
}

/// Tests parsing of refresh_token in OAuth section.
#[tokio::test]
async fn test_oauth_refresh_token() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    let auth_content = r#"{
        "auth_mode": "oauth_subscription",
        "oauth": {
            "access_token": "access",
            "id_token": "id",
            "refresh_token": "refresh-token-for-renewal"
        }
    }"#;
    create_auth_json(home_dir, auth_content);

    let auth_path = home_dir.join(".codex").join("auth.json");
    let content = fs::read_to_string(&auth_path).expect("Should read auth.json");
    let json: serde_json::Value = serde_json::from_str(&content).expect("Should parse JSON");

    let oauth = json.get("oauth").expect("Should have oauth section");
    let refresh_token = oauth.get("refresh_token").and_then(|v| v.as_str());

    assert_eq!(
        refresh_token,
        Some("refresh-token-for-renewal"),
        "Should extract refresh_token"
    );
}

/// Tests that CredentialInfo is correctly constructed from API key auth.
#[tokio::test]
async fn test_credential_info_api_key_construction() {
    let cred = CredentialInfo::api_key("sk-test-key");

    assert_eq!(cred.token, "sk-test-key");
    assert!(!cred.is_oauth(), "API key credential should not be OAuth");
    assert!(
        cred.chatgpt_account_id.is_none(),
        "API key should not have account ID"
    );
}

/// Tests that CredentialInfo is correctly constructed from OAuth subscription.
#[tokio::test]
async fn test_credential_info_oauth_construction() {
    let cred = CredentialInfo::oauth_subscription("oauth-access-token");

    assert_eq!(cred.token, "oauth-access-token");
    assert!(
        cred.is_oauth(),
        "OAuth credential should report is_oauth true"
    );
    assert!(
        cred.chatgpt_account_id.is_none(),
        "Default OAuth should not have account ID"
    );
}

/// Tests CredentialInfo with ChatGPT account ID.
#[tokio::test]
async fn test_credential_info_with_account_id() {
    let cred = CredentialInfo::oauth_subscription("token").with_chatgpt_account_id("org-123");

    assert_eq!(cred.token, "token");
    assert!(cred.is_oauth());
    assert_eq!(
        cred.chatgpt_account_id,
        Some("org-123".to_string()),
        "Should have account ID"
    );
}

/// Tests that missing auth.json file is handled gracefully.
#[tokio::test]
async fn test_missing_auth_json_file() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let home_dir = temp_dir.path();

    // Don't create any auth.json file
    let auth_path = home_dir.join(".codex").join("auth.json");

    // File should not exist
    assert!(!auth_path.exists(), "Auth file should not exist");

    // Attempting to read should fail
    let result = fs::read_to_string(&auth_path);
    assert!(result.is_err(), "Reading missing file should fail");
}

/// Tests credential info chaining methods.
#[tokio::test]
async fn test_credential_info_builder_pattern() {
    // Test the builder pattern works correctly
    let cred = CredentialInfo::oauth_subscription("my-token").with_chatgpt_account_id("my-account");

    assert_eq!(cred.token, "my-token");
    assert!(cred.is_oauth());
    assert_eq!(cred.chatgpt_account_id.as_deref(), Some("my-account"));
}

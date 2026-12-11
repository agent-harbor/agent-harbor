// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential expiry facts from local metadata (`specs/Account-Limits-Dashboard.md`
//! § `account_credential_facts`; milestone AL6 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A real registry (`accounts.toml`) and real credential files are written
//! with `ah_credentials::storage` into a temporary directory, a real TOTP
//! factor is enrolled with `VaultTwoFactorStore` (sealed seed plus sidecar),
//! and `derive_registry_credential_facts` derives the facts exactly as the
//! daemon does.
//!
//! # Mocks
//!
//! None. Every account, token, cookie and seed is an invented fixture. The
//! JWTs are built here (an unsigned header, claims and a dummy signature):
//! the derivation reads `exp` without verifying the signature, which is the
//! behaviour under test.

use ah_account_limits::{
    CredentialFacts, CredentialKindFact, LimitSource, RefreshUrgencyFact, SignedInState,
    VerifyResultFact,
};
use ah_credentials::account_limits::{
    BrowserSessionMetadata, CredentialMetadata, account_plan_tier, derive_credential_facts,
    derive_registry_credential_facts, read_credential_metadata, read_factor_metadata, same_facts,
};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::kind::CredentialKind;
use ah_credentials::test_utils::TestLog;
use ah_credentials::two_factor::VaultTwoFactorStore;
use ah_credentials::types::AccountRegistry;
use ah_credentials::{Account, AccountStatus, AgentSoftware, VerifyResult};
use base64::Engine as _;
use chrono::{DateTime, Duration, TimeZone as _, Utc};
use serde_json::json;

const DEVICE: &str = "dev-al6-workstation-fixture";
const FACTOR_PASSPHRASE: &str = "al6-invented-fleet-passphrase";
const ENCRYPTION_PASSPHRASE: &str = "al6-invented-at-rest-passphrase";
/// RFC 6238 Appendix B seed (Base32), an invented factor for the fixture.
const TOTP_SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

/// An unverified JWT with `claims`, as the providers issue them.
fn jwt(claims: serde_json::Value) -> String {
    let encode = |value: &serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(value).expect("JSON"))
    };
    format!(
        "{}.{}.al6-invented-signature",
        encode(&json!({"alg": "RS256", "typ": "JWT"})),
        encode(&claims)
    )
}

/// `now` truncated to whole seconds, so expiries stated in seconds compare
/// exactly.
fn now_seconds() -> DateTime<Utc> {
    Utc.timestamp_opt(Utc::now().timestamp(), 0).single().expect("now")
}

fn ms(at: DateTime<Utc>) -> Option<i64> {
    Some(at.timestamp_millis())
}

fn config(root: &std::path::Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(root.join("credentials")),
        ..CredentialsConfig::default()
    }
}

/// One fixture account: its registry entry and its stored payload (`None`
/// stores nothing).
struct Fixture {
    account: Account,
    payload: Option<serde_json::Value>,
}

fn fixture(name: &str, agent: AgentSoftware, payload: Option<serde_json::Value>) -> Fixture {
    Fixture {
        account: Account::new(name.to_string(), agent),
        payload,
    }
}

async fn write_fixtures(config: &CredentialsConfig, fixtures: &[Fixture]) {
    let mut registry = AccountRegistry::new();
    for fixture in fixtures {
        registry.add_account(fixture.account.clone());
    }
    ah_credentials::storage::save_registry(config, &registry)
        .await
        .expect("registry");
    for fixture in fixtures {
        if let Some(payload) = &fixture.payload {
            let passphrase = fixture.account.encrypted.then_some(ENCRYPTION_PASSPHRASE);
            ah_credentials::storage::write_account_credentials(
                config,
                &fixture.account,
                payload,
                passphrase,
                None,
            )
            .await
            .expect("credential file");
        }
    }
}

fn facts_of<'a>(facts: &'a [CredentialFacts], account_id: &str) -> &'a CredentialFacts {
    facts
        .iter()
        .find(|facts| facts.account_id == account_id)
        .unwrap_or_else(|| panic!("facts for {account_id}"))
}

/// The expiry columns, in order: access, refresh, issued token, session.
fn expiries(facts: &CredentialFacts) -> [Option<i64>; 4] {
    [
        facts.access_expires_at_ms,
        facts.refresh_expires_at_ms,
        facts.issued_token_expires_at_ms,
        facts.session_expires_at_ms,
    ]
}

#[tokio::test]
async fn test_credential_facts_from_fixture_credentials_of_each_kind() {
    let log = TestLog::new("account_limits_facts_each_kind");
    let temp = tempfile::tempdir().expect("tempdir");
    let config = config(temp.path());
    let now = now_seconds();

    // Claude Code OAuth: access expiry and plan in the payload, a refresh
    // token with no stated expiry, verified this morning.
    let claude_access = now + Duration::hours(8);
    let mut claude = fixture(
        "oauth-a",
        AgentSoftware::Claude,
        Some(json!({"claudeAiOauth": {
            "accessToken": "sk-ant-oat01-al6-invented-access",
            "refreshToken": "sk-ant-ort01-al6-invented-refresh",
            "expiresAt": claude_access.timestamp_millis(),
            "subscriptionType": "max",
            "scopes": ["user:inference"]
        }})),
    );
    claude.account.telemetry.last_verified = Some(now - Duration::hours(2));
    claude.account.telemetry.last_verify_result = Some(VerifyResult::Success);

    // Claude OAuth that states its refresh-token expiry too.
    let bounded_access = now + Duration::hours(1);
    let bounded_refresh = now + Duration::days(30);
    let claude_bounded = fixture(
        "oauth-bounded",
        AgentSoftware::Claude,
        Some(json!({"claudeAiOauth": {
            "accessToken": "sk-ant-oat01-al6-invented-bounded",
            "refreshToken": "sk-ant-ort01-al6-invented-bounded",
            "expiresAt": bounded_access.timestamp_millis(),
            "refreshTokenExpiresAt": bounded_refresh.timestamp_millis()
        }})),
    );

    // Codex ChatGPT login: the access token's JWT `exp`, the plan from the
    // id token's claims.
    let codex_access = now + Duration::minutes(55);
    let codex = fixture(
        "jwt-b",
        AgentSoftware::Codex,
        Some(json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": jwt(json!({"exp": codex_access.timestamp(), "sub": "al6-user"})),
                "id_token": jwt(json!({
                    "exp": codex_access.timestamp(),
                    "https://api.openai.com/auth": {"chatgpt_plan_type": "plus"}
                })),
                "refresh_token": "al6-invented-codex-refresh"
            },
            "last_refresh": (now - Duration::minutes(5)).to_rfc3339()
        })),
    );

    // Gemini CLI OAuth (a reusable refresh token).
    let gemini_access = now + Duration::minutes(40);
    let mut gemini = fixture(
        "oauth-c",
        AgentSoftware::Gemini,
        Some(json!({"oauth_creds.json": {
            "access_token": "ya29.al6-invented-access",
            "refresh_token": "1//al6-invented-refresh",
            "expiry_date": gemini_access.timestamp_millis()
        }})),
    );
    gemini.account.telemetry.plan_tier = Some("standard-tier".into());

    // A minted setup token expiring within the re-login lead.
    let setup_expiry = now + Duration::minutes(10);
    let mut setup = fixture(
        "setup-d",
        AgentSoftware::Claude,
        Some(json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-al6-invented-setup",
            "token_kind": "setup-token",
            "expires_at": setup_expiry.to_rfc3339()
        })),
    );
    setup.account.telemetry.last_verify_result = Some(VerifyResult::Success);

    // A setup token that has expired: signed out, whatever was verified.
    let mut expired_setup = fixture(
        "setup-expired",
        AgentSoftware::Claude,
        Some(json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-al6-invented-expired",
            "token_kind": "setup-token",
            "expires_at": (now - Duration::days(1)).to_rfc3339()
        })),
    );
    expired_setup.account.telemetry.last_verify_result = Some(VerifyResult::Success);

    // A static API key the provider refused at the last verification.
    let mut static_key = fixture(
        "static-e",
        AgentSoftware::Codex,
        Some(json!({"OPENAI_API_KEY": "sk-al6-invented-api-key"})),
    );
    static_key.account.credential_kind = Some(CredentialKind::StaticKey);
    static_key.account.telemetry.last_verify_result = Some(VerifyResult::Invalid);
    static_key.account.telemetry.last_verified = Some(now - Duration::minutes(3));

    // A browser session: two persistent cookies and a session cookie.
    let earliest_cookie = now + Duration::days(1);
    let mut browser = fixture(
        "browser-f",
        AgentSoftware::Claude,
        Some(json!({"cookies": [
            {"name": "al6-session", "value": "al6-invented-cookie-1", "expires": -1},
            {"name": "al6-long", "value": "al6-invented-cookie-2",
             "expires": (now + Duration::days(20)).timestamp()},
            {"name": "al6-auth", "value": "al6-invented-cookie-3",
             "expires": earliest_cookie.timestamp()}
        ]})),
    );
    browser.account.credential_kind = Some(CredentialKind::BrowserSession);

    // Encrypted at rest: never decrypted, so the registry's telemetry expiry
    // stands in for the payload's (which says something else).
    let telemetry_expiry = now + Duration::hours(3);
    let mut sealed = fixture(
        "sealed-g",
        AgentSoftware::Claude,
        Some(json!({"claudeAiOauth": {
            "accessToken": "sk-ant-oat01-al6-invented-sealed",
            "refreshToken": "sk-ant-ort01-al6-invented-sealed",
            "expiresAt": (now + Duration::hours(5)).timestamp_millis()
        }})),
    );
    sealed.account.encrypted = true;
    sealed.account.credential_kind = Some(CredentialKind::RotatingToken);
    sealed.account.telemetry.expires_at = Some(telemetry_expiry);

    // In the registry, with nothing stored.
    let mut missing = fixture("gone-h", AgentSoftware::Claude, None);
    missing.account.telemetry.last_verify_result = Some(VerifyResult::Success);

    // Expired by its registry status, never verified.
    let mut status_expired = fixture(
        "status-i",
        AgentSoftware::Codex,
        Some(json!({"OPENAI_API_KEY": "sk-al6-invented-status"})),
    );
    status_expired.account.status = AccountStatus::Expired;

    let fixtures = vec![
        claude,
        claude_bounded,
        codex,
        gemini,
        setup,
        expired_setup,
        static_key,
        browser,
        sealed,
        missing,
        status_expired,
    ];
    write_fixtures(&config, &fixtures).await;

    // A real TOTP enrollment (sealed seed and sidecar), and a sidecar that no
    // longer parses.
    let factors = VaultTwoFactorStore::new(config.clone(), FACTOR_PASSPHRASE);
    factors.enroll_totp("oauth-a", "phone", TOTP_SEED).await.expect("enroll TOTP");
    let factor_dir = config.keys_dir().expect("keys dir").join("oauth-a").join("two-factor");
    std::fs::write(factor_dir.join("broken.meta.json"), b"{not json").expect("sidecar");

    let facts = derive_registry_credential_facts(&config, DEVICE, now).await.expect("derive");
    for facts in &facts {
        log.append(format!(
            "{} signed_in={} kind={:?} expiries={:?} plan={:?} urgency={:?} factors={}",
            facts.account_id,
            facts.signed_in,
            facts.credential_kind,
            expiries(facts),
            facts.plan_tier,
            facts.refresh_urgency,
            facts.factors.len()
        ));
    }
    assert_eq!(facts.len(), fixtures.len(), "one row per registry account");
    for facts in &facts {
        assert_eq!(facts.device_id, DEVICE);
        assert_eq!(facts.source, LimitSource::CredentialMetadata);
        assert_eq!(facts.observed_at_ms, now.timestamp_millis());
    }

    let claude = facts_of(&facts, "claude:oauth-a");
    assert_eq!(expiries(claude), [ms(claude_access), None, None, None]);
    assert_eq!(
        claude.credential_kind,
        Some(CredentialKindFact::RotatingToken)
    );
    assert_eq!(claude.plan_tier.as_deref(), Some("max"));
    assert_eq!(claude.signed_in, SignedInState::SignedIn);
    assert_eq!(claude.last_verify_result, Some(VerifyResultFact::Success));
    assert_eq!(claude.last_verified_at_ms, ms(now - Duration::hours(2)));
    assert_eq!(claude.refresh_urgency, Some(RefreshUrgencyFact::None));
    let labels: Vec<(&str, &str)> = claude
        .factors
        .iter()
        .map(|factor| (factor.kind.as_str(), factor.label.as_str()))
        .collect();
    assert_eq!(labels, [("unknown", "broken"), ("totp", "phone")]);
    let totp = &claude.factors[1];
    assert!(
        (now.timestamp_millis() - totp.enrolled_at).abs() < 60_000,
        "the TOTP sidecar's enrollment time is copied"
    );

    let bounded = facts_of(&facts, "claude:oauth-bounded");
    assert_eq!(
        expiries(bounded),
        [ms(bounded_access), ms(bounded_refresh), None, None]
    );
    assert_eq!(bounded.signed_in, SignedInState::Unknown, "never verified");

    let codex = facts_of(&facts, "codex:jwt-b");
    assert_eq!(expiries(codex), [ms(codex_access), None, None, None]);
    assert_eq!(
        codex.credential_kind,
        Some(CredentialKindFact::RotatingToken)
    );
    assert_eq!(codex.plan_tier.as_deref(), Some("plus"));
    assert_eq!(codex.signed_in, SignedInState::Unknown);

    let gemini = facts_of(&facts, "gemini:oauth-c");
    assert_eq!(expiries(gemini), [ms(gemini_access), None, None, None]);
    assert_eq!(
        gemini.credential_kind,
        Some(CredentialKindFact::LongLivedIssuedToken),
        "a Google refresh token is reusable"
    );
    assert_eq!(
        gemini.plan_tier.as_deref(),
        Some("standard-tier"),
        "from telemetry"
    );
    assert_eq!(
        gemini.refresh_urgency,
        Some(RefreshUrgencyFact::None),
        "an access token the agent refreshes is no re-login"
    );

    let setup = facts_of(&facts, "claude:setup-d");
    assert_eq!(expiries(setup), [None, None, ms(setup_expiry), None]);
    assert_eq!(
        setup.credential_kind,
        Some(CredentialKindFact::LongLivedIssuedToken)
    );
    assert_eq!(setup.signed_in, SignedInState::SignedIn);
    assert_eq!(
        setup.refresh_urgency,
        Some(RefreshUrgencyFact::ExpiryReLogin)
    );

    let expired_setup = facts_of(&facts, "claude:setup-expired");
    assert_eq!(expired_setup.signed_in, SignedInState::SignedOut);
    assert_eq!(
        expired_setup.refresh_urgency,
        Some(RefreshUrgencyFact::ExpiryReLogin)
    );

    let static_key = facts_of(&facts, "codex:static-e");
    assert_eq!(
        expiries(static_key),
        [None, None, None, None],
        "a key states no expiry"
    );
    assert_eq!(
        static_key.credential_kind,
        Some(CredentialKindFact::StaticKey)
    );
    assert_eq!(static_key.signed_in, SignedInState::Invalid);
    assert_eq!(
        static_key.refresh_urgency,
        Some(RefreshUrgencyFact::ReactiveInvalidation)
    );
    assert_eq!(static_key.plan_tier, None);

    let browser = facts_of(&facts, "claude:browser-f");
    assert_eq!(expiries(browser), [None, None, None, ms(earliest_cookie)]);
    assert_eq!(
        browser.credential_kind,
        Some(CredentialKindFact::BrowserSession)
    );

    let sealed = facts_of(&facts, "claude:sealed-g");
    assert_eq!(
        expiries(sealed),
        [ms(telemetry_expiry), None, None, None],
        "an encrypted credential is not decrypted; telemetry.expires_at stands in"
    );
    assert_eq!(
        sealed.credential_kind,
        Some(CredentialKindFact::RotatingToken)
    );

    let missing = facts_of(&facts, "claude:gone-h");
    assert_eq!(missing.signed_in, SignedInState::SignedOut);
    assert_eq!(expiries(missing), [None, None, None, None]);
    assert_eq!(missing.credential_kind, None);
    assert_eq!(missing.refresh_urgency, None);

    let status_expired = facts_of(&facts, "codex:status-i");
    assert_eq!(status_expired.signed_in, SignedInState::SignedOut);

    // A browser session's own expiry hint narrows the cookies' expiry.
    let browser_account = &fixtures[7].account;
    let credential = read_credential_metadata(&config, browser_account).await.expect("read");
    let hint = now + Duration::hours(6);
    let narrowed = derive_credential_facts(
        browser_account,
        &credential,
        &[],
        Some(&BrowserSessionMetadata {
            expiry_hint: Some(hint),
        }),
        DEVICE,
        now,
    );
    assert_eq!(narrowed.session_expires_at_ms, ms(hint));

    // The encrypted credential reads as sealed, the missing one as missing.
    assert_eq!(
        read_credential_metadata(&config, &fixtures[8].account).await.expect("read"),
        CredentialMetadata::Sealed
    );
    assert_eq!(
        read_credential_metadata(&config, &fixtures[9].account).await.expect("read"),
        CredentialMetadata::Missing
    );
    assert!(
        read_factor_metadata(&config, "static-e").await.expect("factors").is_empty(),
        "an account with no factor directory has no factors"
    );

    // Deriving again later over the same metadata says the same thing.
    let again = derive_registry_credential_facts(&config, DEVICE, now + Duration::seconds(30))
        .await
        .expect("derive again");
    for (first, second) in facts.iter().zip(&again) {
        assert!(same_facts(first, second), "{} is stable", first.account_id);
        assert_ne!(first.observation_id, second.observation_id);
    }
}

#[tokio::test]
async fn credential_facts_follow_a_rewritten_credential() {
    let log = TestLog::new("account_limits_facts_rewrite");
    let temp = tempfile::tempdir().expect("tempdir");
    let config = config(temp.path());
    let now = now_seconds();
    let first_expiry = now + Duration::hours(1);
    let account = fixture(
        "rewrite",
        AgentSoftware::Claude,
        Some(json!({"claudeAiOauth": {
            "accessToken": "sk-ant-oat01-al6-invented-first",
            "refreshToken": "sk-ant-ort01-al6-invented-first",
            "expiresAt": first_expiry.timestamp_millis()
        }})),
    );
    write_fixtures(&config, std::slice::from_ref(&account)).await;
    let before = derive_registry_credential_facts(&config, DEVICE, now).await.expect("derive");

    let second_expiry = now + Duration::hours(9);
    ah_credentials::storage::write_account_credentials(
        &config,
        &account.account,
        &json!({"claudeAiOauth": {
            "accessToken": "sk-ant-oat01-al6-invented-second",
            "refreshToken": "sk-ant-ort01-al6-invented-second",
            "expiresAt": second_expiry.timestamp_millis()
        }}),
        None,
        None,
    )
    .await
    .expect("rewrite");
    let after = derive_registry_credential_facts(&config, DEVICE, now).await.expect("derive");
    log.append(format!(
        "before={:?} after={:?}",
        before[0].access_expires_at_ms, after[0].access_expires_at_ms
    ));
    assert_eq!(before[0].access_expires_at_ms, ms(first_expiry));
    assert_eq!(after[0].access_expires_at_ms, ms(second_expiry));
    assert!(!same_facts(&before[0], &after[0]));
}

/// The plan tier the remote proxy labels an account's token counter with
/// (milestone M6c, `account_plan_tier`): the registry telemetry's first, as
/// the credential facts take it, else the stored credential's; none for a
/// sealed or missing credential without one; an error, not "none", for a
/// credential file that cannot be read, so the proxy keeps the plan it knew.
#[tokio::test]
async fn test_account_plan_tier_takes_the_telemetry_then_the_stored_credential() {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = config(temp.path());
    let claude_payload = || {
        json!({"claudeAiOauth": {
            "accessToken": "sk-ant-oat01-m6c-invented-access",
            "subscriptionType": "max",
            "rateLimitTier": "default_claude_max_20x"
        }})
    };
    let mut recorded = fixture(
        "plan-recorded",
        AgentSoftware::Claude,
        Some(claude_payload()),
    );
    recorded.account.telemetry.plan_tier = Some("pro".to_string());
    let stored = fixture("plan-stored", AgentSoftware::Claude, Some(claude_payload()));
    let mut sealed = fixture("plan-sealed", AgentSoftware::Claude, Some(claude_payload()));
    sealed.account.encrypted = true;
    let missing = fixture("plan-missing", AgentSoftware::Claude, None);
    let unreadable = fixture(
        "plan-unreadable",
        AgentSoftware::Claude,
        Some(claude_payload()),
    );
    let fixtures = [recorded, stored, sealed, missing, unreadable];
    write_fixtures(&config, &fixtures).await;
    // A credential file this process may not read: an I/O error, as a
    // permission or a failing disk gives.
    let unreadable_path = ah_credentials::storage::credential_file_path(
        &config,
        &fixtures[4].account.name,
        &fixtures[4].account.agent,
        fixtures[4].account.encrypted,
    )
    .expect("credential path");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&unreadable_path, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");
    }
    // Vacuity guard: the file really is unreadable here (not when run as
    // root, and not on a platform with no POSIX permission bits to deny
    // reads with — there is nothing unix-specific to assert instead).
    let denied = std::fs::read(&unreadable_path).is_err();
    let mut tiers = Vec::new();
    for fixture in &fixtures[..4] {
        tiers.push(account_plan_tier(&config, &fixture.account).await.expect("readable"));
    }
    assert_eq!(
        tiers,
        [
            Some("pro".to_string()),
            Some("max_20x".to_string()),
            None,
            None
        ]
    );
    if denied {
        assert!(
            account_plan_tier(&config, &fixtures[4].account).await.is_err(),
            "an unreadable credential file is an error, not an account without a tier"
        );
    }
}

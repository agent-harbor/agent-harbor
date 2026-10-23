// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`account_ref_for`]: the [`AccountRef`] a collector is handed
//! (`specs/Account-Limits-Dashboard.md` § Collectors; milestone AL10).
//!
//! The scheduler and the manual-refresh path read the registry here and pass
//! the collector only what one call needs: the account's identity, its limit
//! provider, the account-bound request headers ([`provider_headers`]) and
//! the access credential's expiry. The stored payload is parsed in memory,
//! its raw bytes are wiped when dropped, and the refresh token is never
//! copied anywhere: a collector has nothing to refresh with.

use ah_account_limits::{AccountHeaders, AccountRef, account_id, limit_provider_for};

use super::credential_shape_from_stored;
use super::facts::{MAX_CREDENTIAL_BYTES, StoredCredentialMetadata, kind_fact};
use crate::config::CredentialsConfig;
use crate::provider_headers::{credential_info_from_stored, provider_headers};
use crate::types::Account;

/// Why no [`AccountRef`] can be built for an account. None of these is an
/// error of the account's credential at the provider: the scheduler skips
/// the account and records nothing about its sign-in state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AccountRefUnavailable {
    /// The stored credential is encrypted at rest, and the daemon holds no
    /// passphrase to open it.
    #[error("the stored credential is encrypted")]
    Sealed,
    /// No credential is stored for the account.
    #[error("no credential is stored")]
    Missing,
    /// The stored credential could not be read or parsed.
    #[error("the stored credential could not be read")]
    Unreadable,
    /// The payload has no credential a collector can present.
    #[error("the stored credential has no presentable token")]
    NoPresentableCredential,
}

/// The [`AccountRef`] of `account`, built from its stored credential in the
/// registry `config` names. Never copies a refresh token: the headers come
/// from the access credential alone ([`provider_headers`]), and the expiry is
/// the access credential's.
pub async fn account_ref_for(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<AccountRef, AccountRefUnavailable> {
    if account.encrypted {
        return Err(AccountRefUnavailable::Sealed);
    }
    let path = crate::storage::credential_file_path(config, &account.name, &account.agent, false)
        .map_err(|_| AccountRefUnavailable::Unreadable)?;
    let metadata = match tokio::fs::metadata(&path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(AccountRefUnavailable::Missing);
        }
        Err(_) => return Err(AccountRefUnavailable::Unreadable),
    };
    if !metadata.is_file() || metadata.len() > MAX_CREDENTIAL_BYTES {
        return Err(AccountRefUnavailable::Unreadable);
    }
    // The raw bytes hold the secret and are wiped when dropped.
    let bytes = zeroize::Zeroizing::new(
        tokio::fs::read(&path).await.map_err(|_| AccountRefUnavailable::Unreadable)?,
    );
    let payload: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| AccountRefUnavailable::Unreadable)?;

    let (provider_kind, info) = credential_info_from_stored(account.agent, &payload)
        .ok_or(AccountRefUnavailable::NoPresentableCredential)?;
    let shape = credential_shape_from_stored(account.agent, &payload);
    let stored = StoredCredentialMetadata::from_payload(account.agent, &payload);
    let credential_kind = account.credential_kind.or(stored.kind).map(kind_fact);
    let headers = AccountHeaders::new(provider_headers(provider_kind.name(), &info));

    Ok(AccountRef {
        account_id: account_id(account.agent, &account.name),
        agent: account.agent,
        account_name: account.name.clone(),
        limit_provider: limit_provider_for(account.agent, shape),
        credential_kind,
        headers,
        access_expires_at_ms: stored.access_expires_at.map(|at| at.timestamp_millis()),
        oauth_scopes: oauth_scopes(&payload),
    })
}

/// The OAuth scopes a Claude Code login states (`claudeAiOauth.scopes`, a list
/// of strings, or one space-separated string as OAuth token responses carry
/// it); `None` when the payload states none, so that nothing is assumed.
fn oauth_scopes(payload: &serde_json::Value) -> Option<Vec<String>> {
    let scopes = payload.get("claudeAiOauth")?.get("scopes")?;
    match scopes {
        serde_json::Value::Array(items) => {
            Some(items.iter().filter_map(serde_json::Value::as_str).map(str::to_string).collect())
        }
        serde_json::Value::String(joined) => {
            Some(joined.split_whitespace().map(str::to_string).collect())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_account_limits::{LimitProvider, model::CredentialKindFact};
    use ah_domain_types::AgentSoftware;

    const ACCESS: &str = "sk-ant-oat01-AL10MARKER-ref-access-2b7d";
    const REFRESH: &str = "sk-ant-ort01-AL10MARKER-ref-refresh-8e1c";

    fn config(root: &std::path::Path) -> CredentialsConfig {
        CredentialsConfig {
            ah_home_override: Some(root.to_path_buf()),
            ..CredentialsConfig::default()
        }
    }

    /// A Claude OAuth login yields its bearer and access expiry and never the
    /// refresh token; a missing or encrypted credential yields no reference.
    #[tokio::test]
    async fn account_ref_carries_the_access_credential_and_never_the_refresh_token() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let account = Account::new("work-a".to_string(), AgentSoftware::Claude);
        let expires_at_ms = 1_900_000_000_000_i64;
        crate::storage::write_account_credentials(
            &config,
            &account,
            &serde_json::json!({ "claudeAiOauth": {
                "accessToken": ACCESS,
                "refreshToken": REFRESH,
                "expiresAt": expires_at_ms,
            }}),
            None,
            None,
        )
        .await
        .expect("write the fixture credential");

        let reference = account_ref_for(&config, &account).await.expect("a reference");
        assert_eq!(reference.account_id, "claude:work-a");
        assert_eq!(reference.limit_provider, LimitProvider::Anthropic);
        assert_eq!(
            reference.credential_kind,
            Some(CredentialKindFact::RotatingToken)
        );
        assert_eq!(reference.access_expires_at_ms, Some(expires_at_ms));
        assert_eq!(
            reference.headers.get("authorization"),
            Some(format!("Bearer {ACCESS}").as_str())
        );
        let every_value: Vec<&str> = reference.headers.iter().map(|(_, value)| value).collect();
        assert!(
            every_value.iter().all(|value| !value.contains(REFRESH)),
            "the refresh token is never copied into the reference"
        );
        assert!(
            !format!("{reference:?}").contains(ACCESS),
            "Debug redacts the bearer"
        );

        let missing = Account::new("work-b".to_string(), AgentSoftware::Claude);
        assert_eq!(
            account_ref_for(&config, &missing).await,
            Err(AccountRefUnavailable::Missing)
        );
        let mut sealed = account.clone();
        sealed.encrypted = true;
        assert_eq!(
            account_ref_for(&config, &sealed).await,
            Err(AccountRefUnavailable::Sealed)
        );
    }

    /// The stored login's OAuth scopes reach the reference (a list, or one
    /// space-separated string); a credential that states none says nothing,
    /// so a collector does not assume a scope is missing.
    #[tokio::test]
    async fn account_ref_carries_the_stored_oauth_scopes() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        for (name, scopes, expected) in [
            (
                "listed",
                serde_json::json!(["user:inference", "user:profile"]),
                Some(vec![
                    "user:inference".to_string(),
                    "user:profile".to_string(),
                ]),
            ),
            (
                "joined",
                serde_json::json!("user:inference"),
                Some(vec!["user:inference".to_string()]),
            ),
            ("absent", serde_json::Value::Null, None),
        ] {
            let account = Account::new(name.to_string(), AgentSoftware::Claude);
            let mut oauth = serde_json::json!({
                "accessToken": ACCESS,
                "refreshToken": REFRESH,
                "expiresAt": 1_900_000_000_000_i64,
            });
            if !scopes.is_null() {
                oauth["scopes"] = scopes;
            }
            crate::storage::write_account_credentials(
                &config,
                &account,
                &serde_json::json!({ "claudeAiOauth": oauth }),
                None,
                None,
            )
            .await
            .expect("write the fixture credential");
            let reference = account_ref_for(&config, &account).await.expect("a reference");
            assert_eq!(reference.oauth_scopes, expected, "{name}");
        }
    }
}

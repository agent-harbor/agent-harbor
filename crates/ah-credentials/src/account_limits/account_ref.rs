// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`account_ref_for`]: the [`AccountRef`] a collector is handed
//! (`specs/Account-Limits-Dashboard.md` § Collectors; milestone AL10).
//!
//! The scheduler and the manual-refresh path read the registry here and pass
//! the collector only what one call needs: the account's identity, its limit
//! provider, the account-bound request headers ([`provider_headers`], plus
//! the two a collector needs and the proxy does not: a Gemini CLI login's
//! bearer and a ChatGPT account id read from the id token; milestone AL12b),
//! the access credential's expiry, the OAuth scopes and a Gemini login's
//! configured Google Cloud project. The stored payload is parsed in memory,
//! its raw bytes are wiped when dropped, and the refresh token is never
//! copied anywhere: a collector has nothing to refresh with.

use ah_account_limits::api_collectors::CHATGPT_ACCOUNT_ID_HEADER;
use ah_account_limits::{AccountHeaders, AccountRef, account_id, limit_provider_for};
use ah_domain_types::AgentSoftware;

use super::credential_shape_from_stored;
use super::facts::{MAX_CREDENTIAL_BYTES, StoredCredentialMetadata, jwt_claims, kind_fact};
use crate::config::CredentialsConfig;
use crate::provider_headers::{credential_info_from_stored, json_string_at, provider_headers};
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
    match stored_account_ref(config, account).await {
        // An account whose limits only its browser session can read (a
        // Cursor or Grok login kept in an Agent Harbor browser profile, or
        // a stored credential no collector can present) is handed to the
        // collectors without headers: only the browser collector, which
        // reads the profile the registry names, can serve it (milestone
        // AL13). Nothing of the stored payload is read for it.
        Err(AccountRefUnavailable::Missing | AccountRefUnavailable::NoPresentableCredential)
            if account.browser_profile.is_some() =>
        {
            Ok(browser_only_account_ref(account))
        }
        other => other,
    }
}

/// The header-less [`AccountRef`] of an account the registry gives a browser
/// profile (see [`account_ref_for`]).
fn browser_only_account_ref(account: &Account) -> AccountRef {
    AccountRef {
        account_id: account_id(account.agent, &account.name),
        agent: account.agent,
        account_name: account.name.clone(),
        limit_provider: limit_provider_for(account.agent, None),
        credential_kind: account.credential_kind.map(kind_fact),
        headers: AccountHeaders::default(),
        access_expires_at_ms: None,
        oauth_scopes: None,
        google_cloud_project: None,
        browser_profile: account.browser_profile.clone(),
    }
}

async fn stored_account_ref(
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

    let headers = match credential_info_from_stored(account.agent, &payload) {
        Some((provider_kind, info)) => {
            let mut headers = provider_headers(provider_kind.name(), &info);
            // A ChatGPT login whose payload does not store its account id
            // still names it in its id token, as Codex reads it.
            if account.agent == AgentSoftware::Codex
                && info.is_oauth()
                && !headers.contains_key(CHATGPT_ACCOUNT_ID_HEADER)
            {
                if let Some(account_id) = chatgpt_account_id_claim(&payload) {
                    headers.insert(CHATGPT_ACCOUNT_ID_HEADER.to_string(), account_id);
                }
            }
            headers.into_iter().collect()
        }
        None => gemini_oauth_headers(account.agent, &payload)
            .or_else(|| opencode_collector_headers(account.agent, &payload))
            .ok_or(AccountRefUnavailable::NoPresentableCredential)?,
    };
    let shape = credential_shape_from_stored(account.agent, &payload)
        .or_else(|| opencode_collector_shape(account.agent, &payload));
    let stored = StoredCredentialMetadata::from_payload(account.agent, &payload);
    let credential_kind = account.credential_kind.or(stored.kind).map(kind_fact);

    Ok(AccountRef {
        account_id: account_id(account.agent, &account.name),
        agent: account.agent,
        account_name: account.name.clone(),
        limit_provider: limit_provider_for(account.agent, shape),
        credential_kind,
        headers: AccountHeaders::new(headers),
        access_expires_at_ms: stored.access_expires_at.map(|at| at.timestamp_millis()),
        oauth_scopes: oauth_scopes(&payload),
        google_cloud_project: google_cloud_project(account.agent, &payload),
        browser_profile: account.browser_profile.clone(),
    })
}

/// The bearer header of a Gemini CLI Google OAuth login (the access token of
/// `oauth_creds.json`, under that name in a multi-file payload or at the top
/// of a bare one), for the Code Assist collector. Only the access token:
/// `refresh_token` stays in the payload. `provider_headers`' Gemini mapping
/// presents API keys alone (the proxy's Gemini route takes no OAuth token),
/// so this mapping is the collector's and is not added there.
fn gemini_oauth_headers(
    agent: AgentSoftware,
    payload: &serde_json::Value,
) -> Option<Vec<(String, String)>> {
    if agent != AgentSoftware::Gemini {
        return None;
    }
    let token = json_string_at(payload, &["oauth_creds.json", "access_token"])
        .or_else(|| json_string_at(payload, &["access_token"]))
        .filter(|token| !token.trim().is_empty())?;
    Some(vec![(
        "authorization".to_string(),
        format!("Bearer {token}"),
    )])
}

/// The OpenCode provider-key entries a collector reads, in order, with the
/// credential family each key belongs to. Each is OpenCode's provider-key
/// entry `<provider id>: {type: "api", key}` (`specs/3rd-Party-Agents/OpenCode.md`
/// § Credentials), keyed by the models.dev provider id OpenCode uses:
///
/// * `openrouter`, for the OpenRouter collector (milestone AL14), also read
///   from a bare `OPENROUTER_API_KEY` member;
/// * `deepseek` (`api.deepseek.com`), `moonshotai` (the Kimi platform's
///   international API, `api.moonshot.ai`; not `moonshotai-cn`, a separate
///   account on `api.moonshot.cn`) and `zai-coding-plan`, then `zai`
///   (`api.z.ai`; not the BigModel China entries `zhipuai*`), for the
///   DeepSeek, Kimi and Z.ai collectors (milestone AL20). The provider ids
///   are models.dev's, as the Cline SDK's `provider-keys.ts` maps them
///   (`moonshotai` there is models.dev's key for Moonshot);
/// * `kimi-code` (the Kimi Code membership's key, used against its
///   Anthropic-compatible `api.kimi.ai/coding`), for the Kimi Code key check
///   (milestone AL32). Not a models.dev id: Moonshot's membership has none,
///   and `moonshotai` is its other product;
/// * `minimax` (the MiniMax Token Plan key on the international platform;
///   not `minimax-cn`, a separate account on `www.minimaxi.com`), for the
///   MiniMax collector (milestone AL29). The entry may also carry the
///   account's `group_id` beside the key (specs/Account-Onboarding.md
///   §"Provider catalog"); the collector does not send it.
///
/// `kimi-code` is the **Kimi Code membership**, Moonshot's coding-plan
/// subscription, for which models.dev lists no provider id (milestone AL32).
/// It is a separate product from the pay-as-you-go Kimi API Platform
/// (`moonshotai` above): each one's endpoints refuse the other's key, which
/// is why they are separate families here and resolve to separate limit
/// providers. The membership's collector is the Kimi Code key check against
/// `api.kimi.ai/coding`; the platform's balance collector serves `moonshot`
/// alone and so can never be handed a membership key.
///
/// `provider_headers`' OpenCode mapping presents OpenAI, Anthropic, Google
/// and Copilot credentials and none of these; the mapping is the
/// collectors' and is not added there, so the proxy is unchanged (as
/// [`gemini_oauth_headers`]).
const OPENCODE_COLLECTOR_KEYS: &[(&str, ah_account_limits::CredentialFamily)] = &[
    (
        "openrouter",
        ah_account_limits::CredentialFamily::OpenRouter,
    ),
    ("deepseek", ah_account_limits::CredentialFamily::DeepSeek),
    ("moonshotai", ah_account_limits::CredentialFamily::Moonshot),
    ("kimi-code", ah_account_limits::CredentialFamily::KimiCode),
    ("zai-coding-plan", ah_account_limits::CredentialFamily::Zai),
    ("zai", ah_account_limits::CredentialFamily::Zai),
    // The Token Plan's own models.dev id, which `ah accounts add minimax`
    // seals since MiniMax Code campaign M22, then the pay-as-you-go id that
    // earlier accounts used. A China-region key (`minimax-cn-coding-plan`)
    // is not read: the remains collector asks the international origin only.
    (
        "minimax-coding-plan",
        ah_account_limits::CredentialFamily::Minimax,
    ),
    ("minimax", ah_account_limits::CredentialFamily::Minimax),
];

/// The first key of [`OPENCODE_COLLECTOR_KEYS`] an OpenCode payload stores,
/// with its family; `None` for another agent or a payload storing none.
fn opencode_collector_key(
    agent: AgentSoftware,
    payload: &serde_json::Value,
) -> Option<(String, ah_account_limits::CredentialFamily)> {
    if agent != AgentSoftware::Opencode {
        return None;
    }
    OPENCODE_COLLECTOR_KEYS.iter().find_map(|(entry, family)| {
        let key = json_string_at(payload, &[entry, "key"])
            .or_else(|| json_string_at(payload, &[entry, "api_key"]))
            .or_else(|| {
                (*entry == "openrouter")
                    .then(|| json_string_at(payload, &["OPENROUTER_API_KEY"]))
                    .flatten()
            })?;
        Some((key, *family))
    })
}

/// The bearer header of [`opencode_collector_key`].
fn opencode_collector_headers(
    agent: AgentSoftware,
    payload: &serde_json::Value,
) -> Option<Vec<(String, String)>> {
    let (key, _) = opencode_collector_key(agent, payload)?;
    Some(vec![("authorization".to_string(), format!("Bearer {key}"))])
}

/// The credential shape of [`opencode_collector_key`]: an API key of its
/// family, whose limit provider is `openrouter`, `deepseek`, `moonshot`,
/// `zai` or `minimax` (`ah_account_limits::limit_provider_for`).
fn opencode_collector_shape(
    agent: AgentSoftware,
    payload: &serde_json::Value,
) -> Option<ah_account_limits::CredentialShape> {
    opencode_collector_key(agent, payload).map(|(_, family)| ah_account_limits::CredentialShape {
        family,
        auth: ah_account_limits::CredentialAuth::ApiKey,
    })
}

/// The ChatGPT account id an OpenAI id token names
/// (`https://api.openai.com/auth.chatgpt_account_id`, the claim Codex reads
/// into `IdTokenInfo::chatgpt_account_id`), from `tokens.id_token`. The token
/// is decoded, not verified: the id only selects the workspace whose limits
/// are read, with the account's own bearer.
fn chatgpt_account_id_claim(payload: &serde_json::Value) -> Option<String> {
    let id_token = json_string_at(payload, &["tokens", "id_token"])?;
    let claims = jwt_claims(&id_token)?;
    let account_id = claims.get("https://api.openai.com/auth")?.get("chatgpt_account_id")?;
    let account_id = account_id.as_str()?.trim();
    (!account_id.is_empty()).then(|| account_id.to_string())
}

/// The Google Cloud project a Gemini payload states for Gemini CLI, under the
/// names of the environment variables Gemini CLI reads it from
/// (`GOOGLE_CLOUD_PROJECT`, then `GOOGLE_CLOUD_PROJECT_ID`; `setupUser` in
/// `third-party/gemini-cli/packages/core/src/code_assist/setup.ts`); `None`
/// for another agent or a payload that states none.
fn google_cloud_project(agent: AgentSoftware, payload: &serde_json::Value) -> Option<String> {
    if agent != AgentSoftware::Gemini {
        return None;
    }
    ["GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_PROJECT_ID"]
        .into_iter()
        .filter_map(|name| json_string_at(payload, &[name]))
        .map(|project| project.trim().to_string())
        .find(|project| !project.is_empty())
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

    /// An unsigned JWS whose claims are `claims` (`jwt_claims` decodes
    /// without verifying; the signature part is a placeholder).
    fn unsigned_jwt(claims: serde_json::Value) -> String {
        use base64::Engine as _;
        let encode = |value: &serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
        };
        format!(
            "{}.{}.fixture-signature",
            encode(&serde_json::json!({"alg": "none"})),
            encode(&claims)
        )
    }

    /// Milestone AL12b, ChatGPT: a Codex login's reference carries its
    /// ChatGPT account id, stored or read from the id token's
    /// `https://api.openai.com/auth.chatgpt_account_id` claim, beside the
    /// bearer, and never the refresh token. An API key carries neither.
    #[tokio::test]
    async fn account_ref_carries_the_chatgpt_account_id() {
        const CODEX_ACCESS: &str = "AL12BMARKER-codex-access-6d21";
        const CODEX_REFRESH: &str = "AL12BMARKER-codex-refresh-0f3e";
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let id_token = unsigned_jwt(serde_json::json!({
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct-fixture-from-claim",
                "chatgpt_plan_type": "pro"
            }
        }));
        for (name, payload, expected) in [
            (
                "stored",
                serde_json::json!({"auth_mode": "chatgpt", "tokens": {
                    "access_token": CODEX_ACCESS, "refresh_token": CODEX_REFRESH,
                    "account_id": "acct-fixture-stored", "id_token": id_token}}),
                Some("acct-fixture-stored"),
            ),
            (
                "claimed",
                serde_json::json!({"auth_mode": "chatgpt", "tokens": {
                    "access_token": CODEX_ACCESS, "refresh_token": CODEX_REFRESH,
                    "id_token": id_token}}),
                Some("acct-fixture-from-claim"),
            ),
            (
                "opaque-id-token",
                serde_json::json!({"auth_mode": "chatgpt", "tokens": {
                    "access_token": CODEX_ACCESS, "refresh_token": CODEX_REFRESH,
                    "id_token": "not-a-jwt"}}),
                None,
            ),
            (
                "api-key",
                serde_json::json!({"OPENAI_API_KEY": "sk-AL12BMARKER-key", "tokens": {
                    "id_token": id_token}}),
                None,
            ),
        ] {
            let account = Account::new(name.to_string(), AgentSoftware::Codex);
            crate::storage::write_account_credentials(&config, &account, &payload, None, None)
                .await
                .expect("write the fixture credential");
            let reference = account_ref_for(&config, &account).await.expect("a reference");
            assert_eq!(
                reference.headers.get(CHATGPT_ACCOUNT_ID_HEADER),
                expected,
                "{name}"
            );
            assert!(
                reference.headers.iter().all(|(_, value)| !value.contains(CODEX_REFRESH)),
                "{name}: the refresh token is never copied"
            );
            assert_eq!(reference.google_cloud_project, None, "{name}");
        }
    }

    /// Milestone AL12b, Gemini: a Gemini CLI OAuth login (multi-file or bare
    /// `oauth_creds.json`) yields its bearer, its access expiry and its
    /// configured project, never the refresh token, with the limit provider
    /// `google-code-assist`; a Gemini API key keeps its API-key headers and
    /// `google-api`.
    #[tokio::test]
    async fn account_ref_carries_a_gemini_login_and_its_project() {
        const GEMINI_ACCESS: &str = "ya29.AL12BMARKER-gemini-access-11aa";
        const GEMINI_REFRESH: &str = "1//AL12BMARKER-gemini-refresh-22bb";
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let expires_at_ms = 1_900_000_000_000_i64;
        let creds = serde_json::json!({
            "access_token": GEMINI_ACCESS,
            "refresh_token": GEMINI_REFRESH,
            "token_type": "Bearer",
            "expiry_date": expires_at_ms,
        });
        for (name, payload, project) in [
            (
                "multi-file",
                serde_json::json!({"oauth_creds.json": creds.clone(),
                                   "GOOGLE_CLOUD_PROJECT": " fixture-project-gc "}),
                Some("fixture-project-gc"),
            ),
            (
                "bare",
                {
                    let mut bare = creds.clone();
                    bare["GOOGLE_CLOUD_PROJECT_ID"] = "fixture-project-id".into();
                    bare
                },
                Some("fixture-project-id"),
            ),
            ("no-project", creds.clone(), None),
        ] {
            let account = Account::new(name.to_string(), AgentSoftware::Gemini);
            crate::storage::write_account_credentials(&config, &account, &payload, None, None)
                .await
                .expect("write the fixture credential");
            let reference = account_ref_for(&config, &account).await.expect("a reference");
            assert_eq!(
                reference.limit_provider,
                LimitProvider::GoogleCodeAssist,
                "{name}"
            );
            assert_eq!(
                reference.headers.get("authorization"),
                Some(format!("Bearer {GEMINI_ACCESS}").as_str()),
                "{name}"
            );
            assert_eq!(
                reference.access_expires_at_ms,
                Some(expires_at_ms),
                "{name}"
            );
            assert_eq!(reference.google_cloud_project.as_deref(), project, "{name}");
            assert!(
                reference.headers.iter().all(|(_, value)| !value.contains(GEMINI_REFRESH)),
                "{name}: the refresh token is never copied"
            );
        }

        let key = Account::new("api-key".to_string(), AgentSoftware::Gemini);
        crate::storage::write_account_credentials(
            &config,
            &key,
            &serde_json::json!({"GEMINI_API_KEY": "AIza-AL12BMARKER-key"}),
            None,
            None,
        )
        .await
        .expect("write the fixture credential");
        let reference = account_ref_for(&config, &key).await.expect("a reference");
        assert_eq!(reference.limit_provider, LimitProvider::GoogleApi);
        assert_eq!(reference.headers.get("authorization"), None);
        assert!(reference.headers.get("x-goog-api-key").is_some());
    }

    /// Milestone AL14: OpenCode's GitHub Copilot login yields its `gho_`
    /// token as the bearer and the limit provider `github-copilot`; an
    /// OpenCode OpenRouter key (`openrouter: {type: "api", key}`), which the
    /// proxy's mapping does not present, yields its key and `openrouter` for
    /// the collector; an OpenCode account with an OpenAI key keeps
    /// `openai-api` even beside an OpenRouter key.
    #[tokio::test]
    async fn account_ref_carries_opencode_copilot_and_openrouter_credentials() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        const GITHUB: &str = "gho_AL14MARKER-ref-opencode-copilot-11aa";
        const OPENROUTER: &str = "sk-or-v1-AL14MARKER-ref-openrouter-22bb";
        const OPENAI: &str = "sk-AL14MARKER-ref-openai-33cc";
        for (name, payload, provider, bearer) in [
            (
                "copilot",
                serde_json::json!({ "github-copilot": {
                    "type": "oauth", "refresh": GITHUB, "access": GITHUB, "expires": 0 }}),
                LimitProvider::GithubCopilot,
                GITHUB,
            ),
            (
                "openrouter",
                serde_json::json!({ "openrouter": { "type": "api", "key": OPENROUTER } }),
                LimitProvider::OpenRouter,
                OPENROUTER,
            ),
            (
                "both",
                serde_json::json!({ "openai": { "type": "api", "key": OPENAI },
                                    "openrouter": { "type": "api", "key": OPENROUTER } }),
                LimitProvider::OpenAiApi,
                OPENAI,
            ),
        ] {
            let account = Account::new(name.to_string(), AgentSoftware::Opencode);
            crate::storage::write_account_credentials(&config, &account, &payload, None, None)
                .await
                .expect("write the fixture credential");
            let reference = account_ref_for(&config, &account).await.expect("a reference");
            assert_eq!(reference.limit_provider, provider, "{name}");
            assert_eq!(
                reference.headers.get("authorization"),
                Some(format!("Bearer {bearer}").as_str()),
                "{name}"
            );
            assert_eq!(reference.access_expires_at_ms, None, "{name}");
        }
        // Another agent's payload with an `openrouter` member is not read.
        let codex = Account::new("other".to_string(), AgentSoftware::Codex);
        crate::storage::write_account_credentials(
            &config,
            &codex,
            &serde_json::json!({ "openrouter": { "type": "api", "key": OPENROUTER } }),
            None,
            None,
        )
        .await
        .expect("write the fixture credential");
        assert_eq!(
            account_ref_for(&config, &codex).await,
            Err(AccountRefUnavailable::NoPresentableCredential)
        );
    }

    /// Milestone AL20: OpenCode's DeepSeek, Kimi and Z.ai provider keys
    /// (`deepseek`, `moonshotai`, `zai-coding-plan` or `zai`: `{type: "api",
    /// key}`) yield their key as the bearer and the limit providers
    /// `deepseek`, `moonshot` and `zai`; a Coding Plan key wins over a plain
    /// Z.ai one, and an OpenRouter key over all of them. The China
    /// platforms' entries (`moonshotai-cn`, `zhipuai-coding-plan`) are not
    /// read, nor is another agent's `deepseek` member.
    #[tokio::test]
    async fn account_ref_carries_opencode_deepseek_kimi_and_zai_keys() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        const DEEPSEEK: &str = "sk-AL20MARKER-ref-deepseek-44dd";
        const MOONSHOT: &str = "sk-AL20MARKER-ref-moonshot-55ee";
        const ZAI_PLAN: &str = "AL20MARKER-ref-zai-plan-66ff";
        const ZAI: &str = "AL20MARKER-ref-zai-77aa";
        const OPENROUTER: &str = "sk-or-v1-AL20MARKER-ref-openrouter-88bb";
        const MINIMAX: &str = "AL29MARKER-ref-minimax-99cc";
        let api = |key: &str| serde_json::json!({ "type": "api", "key": key });
        for (name, payload, provider, bearer) in [
            (
                "deepseek",
                serde_json::json!({ "deepseek": api(DEEPSEEK) }),
                LimitProvider::DeepSeek,
                DEEPSEEK,
            ),
            (
                "kimi",
                serde_json::json!({ "moonshotai": api(MOONSHOT) }),
                LimitProvider::Moonshot,
                MOONSHOT,
            ),
            (
                "zai-plan",
                serde_json::json!({ "zai": api(ZAI), "zai-coding-plan": api(ZAI_PLAN) }),
                LimitProvider::Zai,
                ZAI_PLAN,
            ),
            (
                "zai",
                serde_json::json!({ "zai": { "type": "api", "api_key": ZAI } }),
                LimitProvider::Zai,
                ZAI,
            ),
            // Milestone AL29: the MiniMax entry carries its group id beside
            // the key (specs/Account-Onboarding.md); only the key is sent.
            (
                "minimax",
                serde_json::json!({ "minimax": { "type": "api", "key": MINIMAX,
                                                 "group_id": "AL29MARKER-group" } }),
                LimitProvider::Minimax,
                MINIMAX,
            ),
            (
                "openrouter-first",
                serde_json::json!({ "deepseek": api(DEEPSEEK), "openrouter": api(OPENROUTER) }),
                LimitProvider::OpenRouter,
                OPENROUTER,
            ),
        ] {
            let account = Account::new(name.to_string(), AgentSoftware::Opencode);
            crate::storage::write_account_credentials(&config, &account, &payload, None, None)
                .await
                .expect("write the fixture credential");
            let reference = account_ref_for(&config, &account).await.expect("a reference");
            assert_eq!(reference.limit_provider, provider, "{name}");
            assert_eq!(
                reference.headers.get("authorization"),
                Some(format!("Bearer {bearer}").as_str()),
                "{name}"
            );
            assert_eq!(
                reference.headers.iter().count(),
                1,
                "{name}: the bearer only"
            );
            assert_eq!(reference.access_expires_at_ms, None, "{name}");
        }
        for (agent, name, payload) in [
            (
                AgentSoftware::Opencode,
                "china",
                serde_json::json!({ "moonshotai-cn": api(MOONSHOT),
                                    "zhipuai-coding-plan": api(ZAI),
                                    "minimax-cn": api(MINIMAX) }),
            ),
            (
                AgentSoftware::Goose,
                "goose",
                serde_json::json!({ "deepseek": api(DEEPSEEK) }),
            ),
        ] {
            let account = Account::new(name.to_string(), agent);
            crate::storage::write_account_credentials(&config, &account, &payload, None, None)
                .await
                .expect("write the fixture credential");
            assert_eq!(
                account_ref_for(&config, &account).await,
                Err(AccountRefUnavailable::NoPresentableCredential),
                "{name}"
            );
        }
    }

    /// Milestone AL13: an account the registry gives an Agent Harbor browser
    /// profile, whose stored credential is missing, is handed over without
    /// headers but with its profile (only the browser collector can serve
    /// it); without a profile it stays unavailable. A stored, presentable
    /// credential carries the profile beside its headers.
    #[tokio::test]
    async fn a_browser_profile_account_without_a_credential_is_header_less() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let mut grok = Account::new("work-g".to_string(), AgentSoftware::Grok);
        assert_eq!(
            account_ref_for(&config, &grok).await,
            Err(AccountRefUnavailable::Missing)
        );
        grok.browser_profile = Some("work-g-profile".to_string());
        let reference = account_ref_for(&config, &grok).await.expect("a header-less reference");
        assert!(reference.headers.is_empty());
        assert_eq!(reference.browser_profile.as_deref(), Some("work-g-profile"));
        assert_eq!(reference.limit_provider, LimitProvider::Xai);
        assert_eq!(reference.access_expires_at_ms, None);

        let mut claude = Account::new("work-a".to_string(), AgentSoftware::Claude);
        claude.browser_profile = Some("work-a-profile".to_string());
        crate::storage::write_account_credentials(
            &config,
            &claude,
            &serde_json::json!({"claudeAiOauth": {
                "accessToken": ACCESS, "refreshToken": REFRESH,
                "expiresAt": 4_102_444_800_000_i64, "scopes": ["user:profile"]
            }}),
            None,
            None,
        )
        .await
        .expect("write the credential");
        let reference = account_ref_for(&config, &claude).await.expect("a reference");
        assert!(reference.headers.get("authorization").is_some());
        assert_eq!(reference.browser_profile.as_deref(), Some("work-a-profile"));
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode's logins, as `ah credentials import opencode` reads them and the
//! remote LLM proxy serves them (`specs/Remote-LLM-Proxy-Coverage.md` G5,
//! decision Q39 of `specs/Remote-LLM-Proxy-Held-Logins.md`).
//!
//! OpenCode 1.19.0 keeps every provider login in one JSON file,
//! `$XDG_DATA_HOME/opencode/auth.json` (default
//! `~/.local/share/opencode/auth.json`), keyed by provider id; the
//! environment variable `OPENCODE_AUTH_CONTENT`, when it holds JSON, replaces
//! the file as the read source (`packages/opencode/src/auth/index.ts` at tag
//! `v1.19.0`; `specs/3rd-Party-Agents/OpenCode.md` § Credentials). Each entry
//! is `{"type": "api", "key"}`, `{"type": "oauth", "refresh", "access",
//! "expires", "accountId"?, "enterpriseUrl"?}` or `{"type": "wellknown", …}`.
//!
//! [`parse_auth_json`] classifies every entry ([`OpencodeLogin`]) and says
//! why an entry is not served. An entry the proxy serves becomes one account:
//!
//! - **Zen and Go keys** (`opencode`, `opencode-go`) and **provider keys**
//!   (`openai`, `anthropic`, `google` with `type: "api"`) are static: an
//!   `opencode` account storing the entry as OpenCode does.
//! - **The Copilot login** (`github-copilot`): a non-expiring `gho_` GitHub
//!   OAuth token, also static: an `opencode` account.
//! - **The ChatGPT login** (`openai`, `type: "oauth"`) is issued to the Codex
//!   CLI's OAuth client and rotates: it is stored as a **Codex** ChatGPT login
//!   (the held Codex shape, [`crate::held::HeldLoginShape::CodexChatgpt`]),
//!   which the holder's first refresh completes with the `id_token` OpenCode
//!   does not keep.
//! - **The SuperGrok login** (`xai`, `type: "oauth"`) is issued to the grok
//!   CLI's OAuth client and rotates: it is stored as a **grok** OIDC login
//!   ([`crate::held::HeldLoginShape::GrokOidc`]).
//!
//! A held ChatGPT or grok login serves `codex`/`grok` and `opencode`
//! sessions alike (decision Q39, [`crate::held::accounts_serving`]).
//!
//! Nothing here logs or formats a token: [`OpencodeLogin`]'s `Debug`
//! redacts every secret.

use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};

use crate::held::GROK_ISSUER;
use crate::types::AgentSoftware;

/// The variable whose JSON replaces `auth.json` as OpenCode's read source.
pub const AUTH_CONTENT_ENV: &str = "OPENCODE_AUTH_CONTENT";
/// The provider id of OpenCode Zen (pay-as-you-go gateway, `/zen/v1`).
pub const ZEN_PROVIDER: &str = "opencode";
/// The provider id of OpenCode Go (subscription gateway, `/zen/go/v1`).
pub const GO_PROVIDER: &str = "opencode-go";
/// The provider id of the ChatGPT login (and of an OpenAI API key).
pub const OPENAI_PROVIDER: &str = "openai";
/// The provider id of the SuperGrok login.
pub const XAI_PROVIDER: &str = "xai";
/// The provider id of the GitHub Copilot login.
pub const COPILOT_PROVIDER: &str = "github-copilot";
/// The OAuth client OpenCode's SuperGrok login is issued to: the grok CLI's
/// public client (`plugin/xai.ts`, `CLIENT_ID`).
pub const SUPERGROK_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";

/// Which OpenCode gateway a key belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpencodeGateway {
    /// OpenCode Zen: `https://opencode.ai/zen/v1/…`.
    Zen,
    /// OpenCode Go: `https://opencode.ai/zen/go/v1/…`.
    Go,
}

impl OpencodeGateway {
    /// The gateway's provider id in `auth.json`.
    pub fn provider_id(self) -> &'static str {
        match self {
            Self::Zen => ZEN_PROVIDER,
            Self::Go => GO_PROVIDER,
        }
    }

    /// The gateway of a provider id.
    pub fn of_provider(provider: &str) -> Option<Self> {
        match provider {
            ZEN_PROVIDER => Some(Self::Zen),
            GO_PROVIDER => Some(Self::Go),
            _ => None,
        }
    }
}

/// One servable OpenCode login.
#[derive(Clone, PartialEq, Eq)]
pub enum OpencodeLogin {
    /// A Zen or Go key.
    GatewayKey {
        /// Which gateway.
        gateway: OpencodeGateway,
        /// The key.
        key: String,
    },
    /// An API key of a provider the proxy presents keys to.
    ProviderKey {
        /// `openai`, `anthropic` or `google`.
        provider: &'static str,
        /// The key.
        key: String,
    },
    /// The ChatGPT login (Codex's OAuth client; rotating).
    ChatGpt {
        /// The refresh token.
        refresh: String,
        /// The access token.
        access: String,
        /// The ChatGPT account (workspace) id, when OpenCode stored one.
        account_id: Option<String>,
    },
    /// The SuperGrok login (grok CLI's OAuth client; rotating).
    SuperGrok {
        /// The refresh token.
        refresh: String,
        /// The access token.
        access: String,
        /// When the access token expires (`expires`, milliseconds).
        expires_at: Option<DateTime<Utc>>,
    },
    /// The GitHub Copilot login: a non-expiring `gho_` token (github.com).
    Copilot {
        /// The token.
        token: String,
    },
}

impl std::fmt::Debug for OpencodeLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpencodeLogin")
            .field("kind", &self.name_suffix())
            .field("agent", &self.account_agent())
            .finish_non_exhaustive()
    }
}

/// One entry of OpenCode's `auth.json`: its provider id and either the login
/// it is or why it is not served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpencodeEntry {
    /// The entry's key (the provider id).
    pub provider: String,
    /// The login, or why the entry is not imported.
    pub login: Result<OpencodeLogin, String>,
}

/// The provider ids whose API keys an OpenCode account presents on the
/// provider's own hosts (`crate::provider_headers::opencode_provider_key_info`).
/// They are also the provider ids the remote proxy names in such an account's
/// `opencode-key` placeholder descriptor
/// ([`crate::held_placeholder::PlaceholderDescriptor::OpencodeKey`]), and the
/// proxy's own provider names (`ProviderKind::name`) for those families.
pub const PROVIDER_KEY_PROVIDERS: [&str; 3] = ["openai", "anthropic", "google"];

/// A non-empty, trimmed string field of `value`.
fn text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Classify every entry of OpenCode's `auth.json` (or of
/// `OPENCODE_AUTH_CONTENT`), sorted by provider id. A value that is not a
/// JSON object has no entries.
pub fn parse_auth_json(auth: &Value) -> Vec<OpencodeEntry> {
    let Some(entries) = auth.as_object() else {
        return Vec::new();
    };
    let mut parsed: Vec<OpencodeEntry> = entries
        .iter()
        .map(|(provider, entry)| OpencodeEntry {
            provider: provider.clone(),
            login: classify(provider, entry),
        })
        .collect();
    parsed.sort_by(|a, b| a.provider.cmp(&b.provider));
    parsed
}

/// The login one entry is, or why it is not served.
fn classify(provider: &str, entry: &Value) -> Result<OpencodeLogin, String> {
    let kind = text(entry, "type").unwrap_or("");
    match (provider, kind) {
        (ZEN_PROVIDER | GO_PROVIDER, "api") => {
            let key = text(entry, "key").ok_or("the entry has no key")?;
            Ok(OpencodeLogin::GatewayKey {
                gateway: OpencodeGateway::of_provider(provider).expect("a gateway provider id"),
                key: key.to_string(),
            })
        }
        (OPENAI_PROVIDER, "oauth") => {
            let refresh = text(entry, "refresh").ok_or("the ChatGPT login has no refresh token")?;
            let access = text(entry, "access").ok_or("the ChatGPT login has no access token")?;
            Ok(OpencodeLogin::ChatGpt {
                refresh: refresh.to_string(),
                access: access.to_string(),
                account_id: text(entry, "accountId").map(str::to_string),
            })
        }
        (XAI_PROVIDER, "oauth") => {
            let refresh =
                text(entry, "refresh").ok_or("the SuperGrok login has no refresh token")?;
            let access = text(entry, "access").ok_or("the SuperGrok login has no access token")?;
            Ok(OpencodeLogin::SuperGrok {
                refresh: refresh.to_string(),
                access: access.to_string(),
                expires_at: entry
                    .get("expires")
                    .and_then(Value::as_i64)
                    .filter(|millis| *millis > 0)
                    .and_then(DateTime::from_timestamp_millis),
            })
        }
        (COPILOT_PROVIDER, "oauth") => {
            if text(entry, "enterpriseUrl").is_some() {
                return Err(
                    "a GitHub Enterprise Copilot login is not served: the remote proxy routes \
                     api.githubcopilot.com only"
                        .to_string(),
                );
            }
            // OpenCode stores the `gho_` token as both `refresh` and
            // `access` and sends `refresh` (`plugin/github-copilot/copilot.ts`).
            let token = text(entry, "refresh")
                .or_else(|| text(entry, "access"))
                .ok_or("the Copilot login has no token")?;
            Ok(OpencodeLogin::Copilot {
                token: token.to_string(),
            })
        }
        (provider, "api") if PROVIDER_KEY_PROVIDERS.contains(&provider) => {
            let key = text(entry, "key").ok_or("the entry has no key")?;
            let provider = PROVIDER_KEY_PROVIDERS
                .into_iter()
                .find(|known| *known == provider)
                .expect("a provider-key provider id");
            Ok(OpencodeLogin::ProviderKey {
                provider,
                key: key.to_string(),
            })
        }
        (_, "wellknown") => {
            Err("a well-known enterprise login is the organisation's own; it is not served".into())
        }
        (_, "oauth") => Err(format!(
            "the {provider} login is not one the remote proxy serves (OpenCode's ChatGPT, \
             SuperGrok and Copilot logins are)"
        )),
        (_, "api") => Err(format!(
            "the remote proxy presents no {provider} key (OpenCode Zen and Go keys and \
             OpenAI, Anthropic and Google keys are served)"
        )),
        _ => Err("the entry is not an OpenCode login".to_string()),
    }
}

impl OpencodeLogin {
    /// The agent the login is stored for: Codex for the ChatGPT login and
    /// grok for the SuperGrok login (their own held shapes, decision Q39),
    /// OpenCode for everything else.
    pub fn account_agent(&self) -> AgentSoftware {
        match self {
            Self::ChatGpt { .. } => AgentSoftware::Codex,
            Self::SuperGrok { .. } => AgentSoftware::Grok,
            Self::GatewayKey { .. } | Self::ProviderKey { .. } | Self::Copilot { .. } => {
                AgentSoftware::Opencode
            }
        }
    }

    /// Whether the login rotates its refresh token (only a holder may use
    /// it).
    pub fn rotates(&self) -> bool {
        matches!(self, Self::ChatGpt { .. } | Self::SuperGrok { .. })
    }

    /// The account-name suffix of the login (`zen`, `go`, `chatgpt`,
    /// `supergrok`, `copilot`, or the provider id of a provider key).
    pub fn name_suffix(&self) -> &'static str {
        match self {
            Self::GatewayKey {
                gateway: OpencodeGateway::Zen,
                ..
            } => "zen",
            Self::GatewayKey {
                gateway: OpencodeGateway::Go,
                ..
            } => "go",
            Self::ProviderKey { provider, .. } => provider,
            Self::ChatGpt { .. } => "chatgpt",
            Self::SuperGrok { .. } => "supergrok",
            Self::Copilot { .. } => "copilot",
        }
    }

    /// The stored payload of the login's account, at `now`:
    ///
    /// - a key or the Copilot login: OpenCode's own entry, alone
    ///   (`{"opencode": {"type": "api", "key"}}`);
    /// - the ChatGPT login: a Codex `auth.json` in ChatGPT mode (`tokens`
    ///   with the access and refresh tokens and the account id;
    ///   `last_refresh` `now`), without an `id_token`, which the holder's
    ///   first refresh supplies;
    /// - the SuperGrok login: a grok `auth.json` entry keyed
    ///   `https://auth.x.ai::<client id>`, with the grok CLI's client id.
    pub fn stored_payload(&self, now: DateTime<Utc>) -> Value {
        match self {
            Self::GatewayKey { gateway, key } => {
                json!({ gateway.provider_id(): { "type": "api", "key": key } })
            }
            Self::ProviderKey { provider, key } => {
                json!({ *provider: { "type": "api", "key": key } })
            }
            Self::Copilot { token } => json!({
                COPILOT_PROVIDER: { "type": "oauth", "refresh": token, "access": token, "expires": 0 }
            }),
            Self::ChatGpt {
                refresh,
                access,
                account_id,
            } => {
                let mut tokens = json!({ "access_token": access, "refresh_token": refresh });
                if let Some(id) = account_id {
                    tokens["account_id"] = Value::String(id.clone());
                }
                json!({
                    "auth_mode": "chatgpt",
                    "OPENAI_API_KEY": null,
                    "tokens": tokens,
                    "last_refresh": now.to_rfc3339_opts(SecondsFormat::Micros, true),
                })
            }
            Self::SuperGrok {
                refresh,
                access,
                expires_at,
            } => {
                let mut entry = json!({
                    "auth_mode": "oidc",
                    "key": access,
                    "refresh_token": refresh,
                    "create_time": now.to_rfc3339_opts(SecondsFormat::Millis, true),
                    "oidc_issuer": GROK_ISSUER,
                    "oidc_client_id": SUPERGROK_CLIENT_ID,
                });
                if let Some(expires) = expires_at {
                    entry["expires_at"] =
                        Value::String(expires.to_rfc3339_opts(SecondsFormat::Millis, true));
                }
                json!({ format!("{GROK_ISSUER}::{SUPERGROK_CLIENT_ID}"): entry })
            }
        }
    }
}

/// The rotating logins in an OpenCode `auth.json` (`openai` and `xai`
/// OAuth entries) as `(provider id, refresh token)`, for finding the copies
/// of a held login that custody retires: custody retires these entries
/// alone and keeps the file's other logins
/// ([`crate::custody::retire_entries`]).
pub fn rotating_entries(auth: &Value) -> Vec<(&'static str, &str)> {
    [OPENAI_PROVIDER, XAI_PROVIDER]
        .into_iter()
        .filter_map(|provider| auth.get(provider).map(|entry| (provider, entry)))
        .filter(|(_, entry)| text(entry, "type") == Some("oauth"))
        .filter_map(|(provider, entry)| text(entry, "refresh").map(|refresh| (provider, refresh)))
        .collect()
}

/// Whether an OpenCode `auth.json` (or a stored `opencode` payload) holds
/// an OAuth entry whose refresh token may rotate: any `type: "oauth"` entry
/// with a `refresh` token except the Copilot login, whose `refresh` is the
/// non-expiring `gho_` GitHub token itself. Besides the
/// ChatGPT and SuperGrok logins of [`rotating_entries`] this covers the
/// OAuth logins OpenCode keeps that Agent Harbor does not serve (for
/// example `anthropic` or `gitlab`), whose rotation is not ruled out, so a
/// payload carrying one is a single-holder login
/// ([`crate::held::is_single_holder_login`]).
pub fn has_rotating_oauth_entry(auth: &Value) -> bool {
    auth.as_object().is_some_and(|entries| {
        entries.iter().any(|(provider, entry)| {
            provider != COPILOT_PROVIDER
                && text(entry, "type") == Some("oauth")
                && text(entry, "refresh").is_some()
        })
    })
}

/// OpenCode's own `auth.json` files on this host, in the order OpenCode reads
/// its data directory: `$XDG_DATA_HOME/opencode/auth.json`, then
/// `<home>/.local/share/opencode/auth.json`.
pub fn native_auth_files(home: Option<&Path>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(data) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        files.push(PathBuf::from(data).join("opencode").join("auth.json"));
    }
    if let Some(home) = home {
        let default = home.join(".local/share/opencode/auth.json");
        if !files.contains(&default) {
            files.push(default);
        }
    }
    files
}

/// The gateway of a stored OpenCode account that holds a Zen or Go key.
pub fn stored_gateway(payload: &Value) -> Option<OpencodeGateway> {
    [OpencodeGateway::Zen, OpencodeGateway::Go].into_iter().find(|gateway| {
        payload
            .get(gateway.provider_id())
            .and_then(|entry| text(entry, "key"))
            .is_some()
    })
}

/// The Copilot token of a stored OpenCode account, if it holds the Copilot
/// login.
pub fn stored_copilot_token(payload: &Value) -> Option<&str> {
    let entry = payload.get(COPILOT_PROVIDER)?;
    text(entry, "refresh").or_else(|| text(entry, "access"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-23T09:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    /// Every entry shape OpenCode 1.19.0 writes (fake values).
    fn auth_json() -> Value {
        json!({
            "opencode": { "type": "api", "key": "fake-zen-key" },
            "opencode-go": { "type": "api", "key": "fake-go-key" },
            "openai": {
                "type": "oauth",
                "refresh": "fake-chatgpt-refresh",
                "access": "fake-chatgpt-access",
                "expires": 1_790_000_000_000_i64,
                "accountId": "fake-workspace"
            },
            "xai": {
                "type": "oauth",
                "refresh": "fake-xai-refresh",
                "access": "fake-xai-access",
                "expires": 1_790_000_000_000_i64
            },
            "github-copilot": {
                "type": "oauth",
                "refresh": "gho_fakecopilottoken",
                "access": "gho_fakecopilottoken",
                "expires": 0
            },
            "anthropic": { "type": "api", "key": "fake-anthropic-key" },
            "openrouter": { "type": "api", "key": "fake-openrouter-key" },
            "https://example.com": { "type": "wellknown", "key": "X", "token": "fake-token" },
            "gitlab": { "type": "oauth", "refresh": "r", "access": "a", "expires": 1 },
            "broken": "not an object"
        })
    }

    fn entry<'a>(entries: &'a [OpencodeEntry], provider: &str) -> &'a OpencodeEntry {
        entries.iter().find(|entry| entry.provider == provider).expect("entry")
    }

    #[test]
    fn every_entry_shape_is_classified() {
        let entries = parse_auth_json(&auth_json());
        assert_eq!(entries.len(), 10);
        // Sorted, so the import creates accounts in a stable order.
        let providers: Vec<&str> = entries.iter().map(|entry| entry.provider.as_str()).collect();
        let mut sorted = providers.clone();
        sorted.sort_unstable();
        assert_eq!(providers, sorted);

        assert_eq!(
            entry(&entries, "opencode").login,
            Ok(OpencodeLogin::GatewayKey {
                gateway: OpencodeGateway::Zen,
                key: "fake-zen-key".into()
            })
        );
        assert_eq!(
            entry(&entries, "opencode-go").login,
            Ok(OpencodeLogin::GatewayKey {
                gateway: OpencodeGateway::Go,
                key: "fake-go-key".into()
            })
        );
        assert_eq!(
            entry(&entries, "openai").login,
            Ok(OpencodeLogin::ChatGpt {
                refresh: "fake-chatgpt-refresh".into(),
                access: "fake-chatgpt-access".into(),
                account_id: Some("fake-workspace".into()),
            })
        );
        let Ok(OpencodeLogin::SuperGrok { expires_at, .. }) = &entry(&entries, "xai").login else {
            panic!("SuperGrok login");
        };
        assert_eq!(
            *expires_at,
            DateTime::from_timestamp_millis(1_790_000_000_000)
        );
        assert_eq!(
            entry(&entries, "github-copilot").login,
            Ok(OpencodeLogin::Copilot {
                token: "gho_fakecopilottoken".into()
            })
        );
        assert_eq!(
            entry(&entries, "anthropic").login,
            Ok(OpencodeLogin::ProviderKey {
                provider: "anthropic",
                key: "fake-anthropic-key".into()
            })
        );
        for refused in ["openrouter", "https://example.com", "gitlab", "broken"] {
            assert!(entry(&entries, refused).login.is_err(), "{refused}");
        }
        // Not an object: nothing.
        assert!(parse_auth_json(&json!(["x"])).is_empty());
    }

    #[test]
    fn incomplete_and_enterprise_entries_are_refused_with_a_reason() {
        let entries = parse_auth_json(&json!({
            "opencode": { "type": "api", "key": "  " },
            "openai": { "type": "oauth", "refresh": "", "access": "a", "expires": 1 },
            "xai": { "type": "oauth", "refresh": "r", "expires": 1 },
            "github-copilot": {
                "type": "oauth", "refresh": "gho_x", "access": "gho_x", "expires": 0,
                "enterpriseUrl": "github.example.com"
            },
        }));
        for entry in &entries {
            let reason = entry.login.as_ref().expect_err("refused");
            assert!(!reason.is_empty());
        }
        assert!(
            entry(&entries, "github-copilot")
                .login
                .as_ref()
                .unwrap_err()
                .contains("Enterprise")
        );
    }

    #[test]
    fn the_chatgpt_login_becomes_a_held_codex_login() {
        let login = OpencodeLogin::ChatGpt {
            refresh: "fake-refresh".into(),
            access: "fake-access".into(),
            account_id: Some("fake-workspace".into()),
        };
        assert_eq!(login.account_agent(), AgentSoftware::Codex);
        assert!(login.rotates());
        let payload = login.stored_payload(now());
        assert_eq!(
            crate::held::HeldLoginShape::of(AgentSoftware::Codex, &payload),
            Some(crate::held::HeldLoginShape::CodexChatgpt)
        );
        assert_eq!(payload["tokens"]["refresh_token"], "fake-refresh");
        assert_eq!(payload["tokens"]["account_id"], "fake-workspace");
        // OpenCode keeps no id token; the holder's first refresh supplies it.
        assert!(payload["tokens"].get("id_token").is_none());
        // The Codex mapping presents it as a ChatGPT login with the account id.
        let info = crate::provider_headers::codex_credential_info(&payload).expect("info");
        assert!(info.is_oauth());
        assert_eq!(info.chatgpt_account_id.as_deref(), Some("fake-workspace"));
        assert_eq!(
            crate::custody::refresh_token_sha256(AgentSoftware::Codex, &payload),
            Some(crate::held::sha256_hex("fake-refresh"))
        );
    }

    #[test]
    fn the_supergrok_login_becomes_a_held_grok_login() {
        let login = OpencodeLogin::SuperGrok {
            refresh: "fake-refresh".into(),
            access: "fake-access".into(),
            expires_at: DateTime::from_timestamp_millis(1_790_000_000_000),
        };
        assert_eq!(login.account_agent(), AgentSoftware::Grok);
        let payload = login.stored_payload(now());
        let shape = crate::held::HeldLoginShape::of(AgentSoftware::Grok, &payload).expect("grok");
        assert_eq!(
            shape,
            crate::held::HeldLoginShape::GrokOidc {
                entry: format!("https://auth.x.ai::{SUPERGROK_CLIENT_ID}"),
                client_id: SUPERGROK_CLIENT_ID.into(),
            }
        );
        assert_eq!(shape.refresh_token(&payload), Some("fake-refresh"));
        assert_eq!(
            crate::held::access_expires_at(AgentSoftware::Grok, &payload),
            DateTime::from_timestamp_millis(1_790_000_000_000)
        );
    }

    #[test]
    fn static_logins_stay_opencode_entries() {
        for (login, provider) in [
            (
                OpencodeLogin::GatewayKey {
                    gateway: OpencodeGateway::Go,
                    key: "k".into(),
                },
                "opencode-go",
            ),
            (
                OpencodeLogin::Copilot {
                    token: "gho_t".into(),
                },
                "github-copilot",
            ),
            (
                OpencodeLogin::ProviderKey {
                    provider: "openai",
                    key: "k".into(),
                },
                "openai",
            ),
        ] {
            assert_eq!(login.account_agent(), AgentSoftware::Opencode);
            assert!(!login.rotates());
            let payload = login.stored_payload(now());
            assert!(payload.get(provider).is_some(), "{payload}");
            assert!(!crate::kind::CredentialKind::rotates_on_use(None, &payload));
        }
        let go = OpencodeLogin::GatewayKey {
            gateway: OpencodeGateway::Go,
            key: "k".into(),
        }
        .stored_payload(now());
        assert_eq!(stored_gateway(&go), Some(OpencodeGateway::Go));
        let copilot = OpencodeLogin::Copilot {
            token: "gho_t".into(),
        }
        .stored_payload(now());
        assert_eq!(stored_copilot_token(&copilot), Some("gho_t"));
        assert_eq!(stored_gateway(&copilot), None);
    }

    #[test]
    fn rotating_entries_and_debug_never_show_a_secret() {
        let auth = auth_json();
        assert_eq!(
            rotating_entries(&auth),
            vec![
                ("openai", "fake-chatgpt-refresh"),
                ("xai", "fake-xai-refresh")
            ]
        );
        for entry in parse_auth_json(&auth) {
            let shown = format!("{entry:?}");
            assert!(!shown.contains("fake-"), "{shown}");
            assert!(!shown.contains("gho_"), "{shown}");
        }
    }
}

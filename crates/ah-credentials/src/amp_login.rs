// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Amp's logins, as `ah credentials add amp` / `import amp` store them and the
//! remote LLM proxy serves them (`specs/Remote-LLM-Proxy-Coverage.md` G6,
//! `specs/3rd-Party-Agents/Amp.md` § Credentials).
//!
//! Amp has one identity of its own, the **Amp account**; the subscriptions of
//! other vendors (ChatGPT, SuperGrok, Claude, ...) are linked to it on Amp's
//! servers, which run the model turns. The CLI holds one of two credential
//! forms per server (`AMP_URL`, default `https://ampcode.com/`):
//!
//! - an **API key** (`sgamp_user_…`, `sgamp_sa_…`; the legacy login, or
//!   `AMP_API_KEY`): static and shareable, the recommended fleet credential;
//! - an **OAuth login** (`amp login`, WorkOS User Management): a JWT access
//!   token and a refresh token that **rotates** on every refresh
//!   (`POST {apiURL}/user_management/authenticate`, form-encoded
//!   `grant_type=refresh_token`). Only a single holder may use it: the proxy
//!   host takes it into custody ([`crate::held::HeldLoginShape::AmpWorkos`]).
//!
//! The CLI keeps them in `$XDG_DATA_HOME/amp/secrets.json` (default
//! `~/.local/share/amp/secrets.json`), mode `0600`, keyed by server:
//! `apiKey@<server>` holds the API key or the OAuth access token,
//! `oauth-refresh-token@<server>` the refresh token. `accounts.json` beside
//! it holds the non-secret account list. Every server's entries share the one
//! file, so custody retires only the entries of the held login
//! ([`secret_entries_holding`], [`crate::custody::retire_entries`]).
//!
//! The stored payload of an `amp` account ([`AmpLogin::stored_payload`]):
//!
//! - API key: `{"auth_mode": "api-key", "server_url", "api_key"}`;
//! - OAuth login: `{"auth_mode": "workos", "server_url", "access_token",
//!   "refresh_token", "client_id", "api_url"}`, where `client_id` and
//!   `api_url` are the server's answer to `GET {server}/api/auth/oauth-config`
//!   at import ([`WorkosClient`]), never values compiled in here.
//!
//! Nothing here logs or formats a token: [`AmpLogin`]'s `Debug` redacts it.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::held::sha256_hex;

/// The variable that selects Amp's server.
pub const AMP_URL_ENV: &str = "AMP_URL";
/// The variable whose API key takes precedence over Amp's saved accounts.
pub const AMP_API_KEY_ENV: &str = "AMP_API_KEY";
/// Amp's production server, the default of [`AMP_URL_ENV`].
pub const DEFAULT_SERVER_URL: &str = "https://ampcode.com/";
/// The path of the server's OAuth configuration
/// (`{clientID, apiURL, defaultLoginMethod, ...}`).
pub const OAUTH_CONFIG_PATH: &str = "/api/auth/oauth-config";
/// The path of WorkOS User Management's token grant under `apiURL`.
pub const WORKOS_AUTHENTICATE_PATH: &str = "/user_management/authenticate";
/// The `auth_mode` of a stored API key.
pub const AUTH_MODE_API_KEY: &str = "api-key";
/// The `auth_mode` of a stored OAuth (WorkOS) login.
pub const AUTH_MODE_WORKOS: &str = "workos";
/// The prefix of the `secrets.json` key holding the bearer for a server.
const API_KEY_PREFIX: &str = "apiKey@";
/// The prefix of the `secrets.json` key holding the refresh token for a
/// server.
const REFRESH_TOKEN_PREFIX: &str = "oauth-refresh-token@";
/// The prefixes of Amp's API keys the binary recognises (user, service
/// account, git user).
const API_KEY_SHAPES: [&str; 1] = ["sgamp_"];

/// The OAuth client of a server's logins, from its `oauth-config` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkosClient {
    /// `clientID`: the WorkOS client the logins are issued to.
    pub client_id: String,
    /// `apiURL`: the WorkOS API origin (`https://authapi.ampcode.com` in
    /// production), without a trailing slash.
    pub api_url: String,
}

impl WorkosClient {
    /// Read the `oauth-config` answer of `server`. The client id must be a
    /// plain identifier, and the API URL an `https` origin (no credentials,
    /// path, query or fragment) on the server's own host or one of its
    /// subdomains ([`api_url_belongs_to_server`]): the proxy host sends the
    /// login's refresh token there, so an answer naming any other host is
    /// refused, and neither a tampered configuration nor an edited stored
    /// login can steer the refresh token elsewhere.
    pub fn from_oauth_config(config: &Value, server: &str) -> Result<Self, String> {
        let client_id = text(config, "clientID")
            .filter(|id| is_identifier(id))
            .ok_or("the server's OAuth configuration names no valid clientID")?;
        let api_url = text(config, "apiURL")
            .and_then(|url| reqwest::Url::parse(url).ok())
            .filter(|url| {
                url.scheme() == "https"
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .ok_or("the server's OAuth configuration names no https apiURL origin")?;
        if !api_url_belongs_to_server(&api_url, server) {
            return Err(format!(
                "the server's OAuth configuration names an apiURL on {}, which is neither the \
                 server's host nor one of its subdomains",
                api_url.host_str().unwrap_or_default()
            ));
        }
        Ok(Self {
            client_id: client_id.to_string(),
            api_url: api_url.as_str().trim_end_matches('/').to_string(),
        })
    }

    /// The token endpoint: `{api_url}/user_management/authenticate`.
    pub fn token_endpoint(&self) -> String {
        format!("{}{WORKOS_AUTHENTICATE_PATH}", self.api_url)
    }
}

/// The lower-cased host of `url`, without a trailing dot.
fn host_of(url: &reqwest::Url) -> Option<String> {
    url.host_str().map(|host| host.trim_end_matches('.').to_ascii_lowercase())
}

/// Whether `api_url` is on the host of `server` or one of its subdomains
/// (production: `authapi.ampcode.com` for `https://ampcode.com/`). A
/// server's WorkOS API is its own: production's lives on a subdomain of
/// `ampcode.com`, a self-hosted server names its own host.
fn api_url_belongs_to_server(api_url: &reqwest::Url, server: &str) -> bool {
    let Some(server_host) = reqwest::Url::parse(server.trim()).ok().as_ref().and_then(host_of)
    else {
        return false;
    };
    host_of(api_url).is_some_and(|api_host| {
        api_host == server_host || api_host.ends_with(&format!(".{server_host}"))
    })
}

/// Whether `server` is Amp's production server ([`DEFAULT_SERVER_URL`]),
/// the only one the remote LLM proxy serves (it intercepts `ampcode.com`
/// only, so a self-hosted server's key must never be presented there).
pub fn is_production_server(server: &str) -> bool {
    normalize_server_url(server) == DEFAULT_SERVER_URL
}

/// The server of a stored `amp` account (`server_url`; an account stored
/// without one is the production server's).
pub fn stored_server_url(payload: &Value) -> String {
    text(payload, "server_url").map_or_else(|| DEFAULT_SERVER_URL.to_string(), normalize_server_url)
}

/// One Amp login of a server.
#[derive(Clone, PartialEq, Eq)]
pub enum AmpLogin {
    /// An API key (static).
    ApiKey {
        /// The key.
        key: String,
    },
    /// An OAuth (WorkOS) login (rotating).
    Workos {
        /// The access token (a JWT; the bearer).
        access: String,
        /// The refresh token.
        refresh: String,
    },
}

impl std::fmt::Debug for AmpLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AmpLogin")
            .field("kind", &self.kind_name())
            .finish_non_exhaustive()
    }
}

impl AmpLogin {
    /// `api-key` or `workos`.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::ApiKey { .. } => AUTH_MODE_API_KEY,
            Self::Workos { .. } => AUTH_MODE_WORKOS,
        }
    }

    /// Whether the login rotates its refresh token (only a holder may use
    /// it).
    pub fn rotates(&self) -> bool {
        matches!(self, Self::Workos { .. })
    }

    /// The stored payload of the login for `server` (`client` is required
    /// for an OAuth login: its refresh needs the client id and API URL).
    pub fn stored_payload(&self, server: &str, client: Option<&WorkosClient>) -> Option<Value> {
        let server_url = normalize_server_url(server);
        Some(match self {
            Self::ApiKey { key } => json!({
                "auth_mode": AUTH_MODE_API_KEY,
                "server_url": server_url,
                "api_key": key,
            }),
            Self::Workos { access, refresh } => {
                let client = client?;
                json!({
                    "auth_mode": AUTH_MODE_WORKOS,
                    "server_url": server_url,
                    "access_token": access,
                    "refresh_token": refresh,
                    "client_id": client.client_id,
                    "api_url": client.api_url,
                })
            }
        })
    }
}

/// A non-empty, trimmed string field of `value`.
fn text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Whether `value` is a short identifier (`[A-Za-z0-9._-]`, 1-128 bytes).
fn is_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// Whether `key` has the shape of an Amp API key (`sgamp_…`).
pub fn is_api_key_shape(key: &str) -> bool {
    let key = key.trim();
    API_KEY_SHAPES.iter().any(|prefix| key.starts_with(prefix))
        && key.len() > 8
        && key.bytes().all(|byte| byte.is_ascii_graphic())
}

/// `server` as Amp keys its secrets: an origin URL with one trailing slash
/// (`https://ampcode.com/`).
pub fn normalize_server_url(server: &str) -> String {
    format!("{}/", server.trim().trim_end_matches('/'))
}

/// The server Amp uses: `AMP_URL` when set, else [`DEFAULT_SERVER_URL`].
pub fn server_url(amp_url: Option<&str>) -> String {
    amp_url
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map_or_else(|| DEFAULT_SERVER_URL.to_string(), normalize_server_url)
}

/// The value of `prefix<server>` in `secrets` (the server compared without
/// its trailing slash), and its key.
fn secret_for<'a>(secrets: &'a Value, prefix: &str, server: &str) -> Option<(&'a str, &'a str)> {
    let wanted = server.trim().trim_end_matches('/');
    secrets.as_object()?.iter().find_map(|(key, value)| {
        let rest = key.strip_prefix(prefix)?;
        if rest.trim_end_matches('/') != wanted {
            return None;
        }
        let value = value.as_str().map(str::trim).filter(|value| !value.is_empty())?;
        Some((key.as_str(), value))
    })
}

/// The login `secrets` (Amp's `secrets.json`) holds for `server`: an OAuth
/// login when it has a refresh token for the server, else an API key, else
/// `None`. A bearer without a refresh token that is not an `sgamp_` key is
/// refused with a reason (an OAuth access token whose refresh token is gone
/// cannot be served).
pub fn login_of_secrets(secrets: &Value, server: &str) -> Result<Option<AmpLogin>, String> {
    let bearer = secret_for(secrets, API_KEY_PREFIX, server).map(|(_, value)| value);
    let refresh = secret_for(secrets, REFRESH_TOKEN_PREFIX, server).map(|(_, value)| value);
    match (bearer, refresh) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err(format!(
            "the OAuth login for {server} has a refresh token but no access token"
        )),
        (Some(access), Some(refresh)) => Ok(Some(AmpLogin::Workos {
            access: access.to_string(),
            refresh: refresh.to_string(),
        })),
        (Some(key), None) if is_api_key_shape(key) => Ok(Some(AmpLogin::ApiKey {
            key: key.to_string(),
        })),
        (Some(_), None) => Err(format!(
            "the login for {server} is neither an API key (`sgamp_…`) nor an OAuth login with a \
             refresh token"
        )),
    }
}

/// The keys of `secrets` (Amp's `secrets.json`) that make up the copy of
/// the OAuth login whose refresh token's SHA-256 is `sha`: its
/// `oauth-refresh-token@<server>` entry and the `apiKey@<server>` entry of
/// the same server. Empty when the file does not hold that login.
pub fn secret_entries_holding(secrets: &Value, sha: &str) -> Vec<String> {
    let Some(entries) = secrets.as_object() else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for (key, value) in entries {
        let Some(server) = key.strip_prefix(REFRESH_TOKEN_PREFIX) else {
            continue;
        };
        let Some(refresh) = value.as_str().map(str::trim) else {
            continue;
        };
        if refresh.is_empty() || sha256_hex(refresh) != sha {
            continue;
        }
        keys.push(key.clone());
        if let Some((bearer_key, _)) = secret_for(secrets, API_KEY_PREFIX, server) {
            keys.push(bearer_key.to_string());
        }
    }
    keys
}

/// Amp's data directories on this host, in the order Amp reads them:
/// `$XDG_DATA_HOME/amp`, then `<home>/.local/share/amp`.
fn data_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        dirs.push(PathBuf::from(data).join("amp"));
    }
    if let Some(home) = home {
        let default = home.join(".local/share/amp");
        if !dirs.contains(&default) {
            dirs.push(default);
        }
    }
    dirs
}

/// Amp's `secrets.json` files on this host ([`data_dirs`] order).
pub fn native_secret_files(home: Option<&Path>) -> Vec<PathBuf> {
    data_dirs(home).into_iter().map(|dir| dir.join("secrets.json")).collect()
}

/// The bearer of a stored `amp` account: the API key, or the OAuth login's
/// current access token.
pub fn stored_bearer(payload: &Value) -> Option<&str> {
    match text(payload, "auth_mode") {
        Some(AUTH_MODE_API_KEY) => text(payload, "api_key"),
        Some(AUTH_MODE_WORKOS) => text(payload, "access_token"),
        // An API key stored bare, or as the variable Amp reads.
        _ => text(payload, "api_key").or_else(|| text(payload, AMP_API_KEY_ENV)),
    }
}

/// The OAuth client of a stored OAuth login (`client_id`, `api_url`), when
/// the payload is one ([`crate::held::HeldLoginShape::AmpWorkos`]) and its
/// `api_url` belongs to its `server_url` ([`WorkosClient::from_oauth_config`],
/// checked on every use: a stored login edited to name another host is
/// neither held nor refreshed there).
pub fn stored_workos_client(payload: &Value) -> Option<WorkosClient> {
    if text(payload, "auth_mode") != Some(AUTH_MODE_WORKOS) {
        return None;
    }
    text(payload, "refresh_token")?;
    text(payload, "access_token")?;
    WorkosClient::from_oauth_config(
        &json!({
            "clientID": text(payload, "client_id")?,
            "apiURL": text(payload, "api_url")?,
        }),
        &stored_server_url(payload),
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "https://ampcode.com/";

    fn client() -> WorkosClient {
        WorkosClient::from_oauth_config(
            &json!({
                "clientID": "client_fake01",
                "apiURL": "https://authapi.ampcode.com/",
                "defaultLoginMethod": "oauth",
            }),
            SERVER,
        )
        .expect("client")
    }

    #[test]
    fn oauth_config_is_validated() {
        let client = client();
        assert_eq!(client.client_id, "client_fake01");
        assert_eq!(client.api_url, "https://authapi.ampcode.com");
        assert_eq!(
            client.token_endpoint(),
            "https://authapi.ampcode.com/user_management/authenticate"
        );
        for bad in [
            json!({ "apiURL": "https://authapi.ampcode.com" }),
            json!({ "clientID": "a b", "apiURL": "https://authapi.ampcode.com" }),
            json!({ "clientID": "c", "apiURL": "http://authapi.ampcode.com" }),
            json!({ "clientID": "c", "apiURL": "not a url" }),
            // The refresh token is sent to the API URL: only the server's
            // own host or a subdomain of it, and only an origin.
            json!({ "clientID": "c", "apiURL": "https://attacker.example.test" }),
            json!({ "clientID": "c", "apiURL": "https://ampcode.com.attacker.example.test" }),
            json!({ "clientID": "c", "apiURL": "https://evilampcode.com" }),
            // Userinfo in the URL (built at run time: `user` and the host).
            json!({ "clientID": "c", "apiURL": format!("https://user{}authapi.ampcode.com", '@') }),
            json!({ "clientID": "c", "apiURL": "https://authapi.ampcode.com/redirect?to=x" }),
        ] {
            assert!(
                WorkosClient::from_oauth_config(&bad, SERVER).is_err(),
                "{bad}"
            );
        }
        // A self-hosted server's WorkOS API is on its own host.
        let own = json!({ "clientID": "c", "apiURL": "https://amp.example.test:8443" });
        assert!(WorkosClient::from_oauth_config(&own, "https://amp.example.test/").is_ok());
        assert!(WorkosClient::from_oauth_config(&own, SERVER).is_err());
        assert!(is_production_server("https://ampcode.com"));
        assert!(!is_production_server("https://amp.example.test/"));
    }

    /// A stored login whose `api_url` was edited to another host is not an
    /// OAuth login the proxy holds or refreshes.
    #[test]
    fn a_stored_login_naming_a_foreign_api_url_is_not_held() {
        let payload = AmpLogin::Workos {
            access: "fake-access-jwt".into(),
            refresh: "fake-refresh".into(),
        }
        .stored_payload(SERVER, Some(&client()))
        .expect("payload");
        assert!(stored_workos_client(&payload).is_some());
        let mut tampered = payload.clone();
        tampered["api_url"] = json!("https://attacker.example.test");
        assert!(stored_workos_client(&tampered).is_none());
        assert_eq!(
            crate::held::HeldLoginShape::of(crate::AgentSoftware::Amp, &tampered),
            None
        );
        // Nor may the server be swapped under the API URL.
        let mut moved = payload;
        moved["server_url"] = json!("https://amp.example.test/");
        assert!(stored_workos_client(&moved).is_none());
    }

    #[test]
    fn secrets_are_read_per_server() {
        let secrets = json!({
            "apiKey@https://ampcode.com/": "fake-access-jwt",
            "oauth-refresh-token@https://ampcode.com/": "fake-refresh",
            "apiKey@https://amp.example.test": "sgamp_user_fakekey0001",
            "unrelated": "x",
        });
        assert_eq!(
            login_of_secrets(&secrets, SERVER),
            Ok(Some(AmpLogin::Workos {
                access: "fake-access-jwt".into(),
                refresh: "fake-refresh".into(),
            }))
        );
        // Trailing slashes do not matter.
        assert_eq!(
            login_of_secrets(&secrets, "https://amp.example.test/"),
            Ok(Some(AmpLogin::ApiKey {
                key: "sgamp_user_fakekey0001".into()
            }))
        );
        assert_eq!(login_of_secrets(&secrets, "https://other.test"), Ok(None));
        // A bearer that is no key and has no refresh token is refused.
        let orphan = json!({ "apiKey@https://ampcode.com/": "eyJ.fake.jwt" });
        assert!(login_of_secrets(&orphan, SERVER).is_err());
        let refresh_only = json!({ "oauth-refresh-token@https://ampcode.com/": "r" });
        assert!(login_of_secrets(&refresh_only, SERVER).is_err());
    }

    #[test]
    fn the_held_login_entries_are_found_by_refresh_token_hash() {
        let secrets = json!({
            "apiKey@https://ampcode.com/": "fake-access-jwt",
            "oauth-refresh-token@https://ampcode.com/": "fake-refresh",
            "apiKey@https://amp.example.test/": "sgamp_user_fakekey0001",
        });
        let mut keys = secret_entries_holding(&secrets, &sha256_hex("fake-refresh"));
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "apiKey@https://ampcode.com/".to_string(),
                "oauth-refresh-token@https://ampcode.com/".to_string(),
            ]
        );
        assert!(secret_entries_holding(&secrets, &sha256_hex("other")).is_empty());
        assert!(secret_entries_holding(&json!(["x"]), &sha256_hex("x")).is_empty());
    }

    #[test]
    fn stored_payloads_and_their_bearer() {
        let key = AmpLogin::ApiKey {
            key: "sgamp_user_fakekey0001".into(),
        };
        assert!(!key.rotates());
        let payload = key.stored_payload("https://ampcode.com", None).expect("payload");
        assert_eq!(payload["server_url"], SERVER);
        assert_eq!(stored_bearer(&payload), Some("sgamp_user_fakekey0001"));
        assert!(stored_workos_client(&payload).is_none());
        assert!(!crate::kind::CredentialKind::rotates_on_use(None, &payload));

        let oauth = AmpLogin::Workos {
            access: "fake-access-jwt".into(),
            refresh: "fake-refresh".into(),
        };
        assert!(oauth.rotates());
        assert!(
            oauth.stored_payload(SERVER, None).is_none(),
            "needs a client"
        );
        let payload = oauth.stored_payload(SERVER, Some(&client())).expect("payload");
        assert_eq!(stored_bearer(&payload), Some("fake-access-jwt"));
        assert_eq!(stored_workos_client(&payload), Some(client()));
        assert!(crate::kind::CredentialKind::rotates_on_use(None, &payload));
        assert_eq!(
            crate::held::HeldLoginShape::of(crate::AgentSoftware::Amp, &payload),
            Some(crate::held::HeldLoginShape::AmpWorkos {
                client_id: "client_fake01".into(),
                api_url: "https://authapi.ampcode.com".into(),
            })
        );
        let shown = format!("{oauth:?}{key:?}");
        assert!(
            !shown.contains("fake-") && !shown.contains("sgamp_"),
            "{shown}"
        );
    }

    #[test]
    fn api_key_shapes() {
        assert!(is_api_key_shape("sgamp_user_0123456789"));
        assert!(is_api_key_shape("sgamp_sa_0123456789"));
        assert!(!is_api_key_shape("sgamp_"));
        assert!(!is_api_key_shape("eyJhbGciOi.x.y"));
        assert!(!is_api_key_shape("sgamp_user with space"));
        assert_eq!(server_url(None), SERVER);
        assert_eq!(
            server_url(Some(" https://amp.example.test ")),
            "https://amp.example.test/"
        );
    }
}

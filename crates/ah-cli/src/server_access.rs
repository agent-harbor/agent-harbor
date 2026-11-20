// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which server, and with which credential: the one resolution every
//! REST-backed command shares (Self-Hosted-Fleet.md §3.5).
//!
//! `ah agent start`, the `ah session` commands and `ah session attach` accept
//! `--server <NAME|URL>`. The value is resolved by
//! [`crate::login::resolve_named_server`] — the resolver `ah login` uses — to a
//! URL and the API key its `[servers.<name>]` catalog entry carries. The
//! credential is then, in order:
//!
//! 1. the **user login** `ah login` stored for that URL
//!    (`specs/Hub-User-Login.md` HUL-AREQ2), renewed like a session; when the
//!    hub ended it, resolving fails with
//!    [`ah_rest_client::user_login_ended_message`] instead of falling back to
//!    a device credential (HUL-AREQ4);
//! 2. the session `ah login` stored for that URL, renewed when it is known to
//!    be expired or the server refuses it
//!    ([`crate::login::renewal::StoredSessionRenewal`]): a hosted platform
//!    session, or an OSS hub's device session, which that hub accepts outside
//!    enrolment only while its `auth.device-credentials` allows (HUL-AREQ5);
//! 3. the catalog entry's API key (`Authorization: ApiKey`);
//! 4. none.
//!
//! An explicit credential (`--api-key`, `--bearer-token`, or their
//! environment variables) is the caller's and wins over both; that precedence
//! lives with the flags in [`crate::rest_cli`].

use std::path::PathBuf;
use std::sync::Arc;

use ah_rest_client::{AuthConfig, AuthMethod, CredentialRenewal, RestClient};
use anyhow::{Context, Result};

use crate::config::{Config, ConfigResult};
use crate::login::renewal::StoredSessionRenewal;
use crate::login::session::SessionStore;
use crate::server_catalog::CatalogRead;

/// Where servers and sessions are looked up: the user configuration that
/// holds the `[servers.<name>]` catalog, and the credentials directory that
/// holds the session store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAccessContext {
    pub user_config_path: PathBuf,
    pub credentials_dir: Option<PathBuf>,
    /// Whether resolving a server first migrates an inline `api_key` of the
    /// catalog into the key store (RMODE-AREQ1). The constructors choose the
    /// migration, as a user-facing command does; the daemon's contexts are
    /// [`Self::read_only`].
    pub catalog_read: CatalogRead,
}

impl ServerAccessContext {
    /// The context a configuration resolution produced.
    pub fn from_resolution(
        paths: &config_core::paths::Paths,
        resolved_json: &serde_json::Value,
        provenance: &config_core::provenance::Provenance,
    ) -> Self {
        let credentials_dir = ah_credentials::CredentialsConfig::from_resolved_config(
            resolved_json,
            provenance,
            crate::config::base_config_dir(paths),
        )
        .ok()
        .and_then(|cfg| cfg.storage_dir().ok());
        Self {
            user_config_path: paths.user.clone(),
            credentials_dir,
            catalog_read: CatalogRead::MigrateInlineKeys,
        }
    }

    /// This context, reading the catalog as it is: never migrating an inline
    /// key, never writing the user configuration. For the daemon.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.catalog_read = CatalogRead::ReadOnly;
        self
    }

    /// The context of a full configuration result.
    pub fn from_config_result(config: &ConfigResult) -> Self {
        Self::from_resolution(&config.paths, &config.resolved_json, &config.provenance)
    }

    /// The context `config` was resolved with, or the discovered default for a
    /// `Config` that did not come from a resolution.
    pub fn for_config(config: &Config) -> Self {
        config.server_access.clone().unwrap_or_else(Self::discover)
    }

    /// The context of a full configuration resolution from the process
    /// environment and working directory, falling back to the default
    /// locations when the configuration cannot be resolved.
    pub fn discover() -> Self {
        match crate::config::load_config(None, None, None) {
            Ok(config) => Self::from_config_result(&config),
            Err(error) => {
                tracing::debug!("server lookup uses the default locations: {error:#}");
                let paths = config_core::paths::discover_paths(None);
                Self::from_resolution(
                    &paths,
                    &serde_json::Value::Null,
                    &config_core::provenance::Provenance::default(),
                )
            }
        }
    }
}

/// A resolved server and the credential to present to it.
pub struct ServerAccess {
    /// The server's base URL.
    pub url: String,
    /// The catalog entry's further addresses of the same server, tried in
    /// order after `url` by a caller that walks them (Self-Hosted-Fleet.md
    /// §3.10); empty for a raw URL or a single-address entry. They share
    /// `url`'s scheme, port and path (checked when resolved).
    pub fallback_urls: Vec<String>,
    /// The `[servers.<name>]` entry it resolved from, if any.
    pub catalog_name: Option<String>,
    /// The credential to present.
    pub method: AuthMethod,
    /// Renews `method` when it is a stored session.
    pub renewal: Option<Arc<StoredSessionRenewal>>,
    /// `method` is a stored session already past its expiry: renew before the
    /// first request.
    pub renew_first: bool,
}

// Hand-written: `AuthMethod`'s `Debug` already redacts; this keeps the
// renewal opaque too.
impl std::fmt::Debug for ServerAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerAccess")
            .field("url", &self.url)
            .field("fallback_urls", &self.fallback_urls.len())
            .field("catalog_name", &self.catalog_name)
            .field("method", &self.method)
            .field("renewal", &self.renewal.is_some())
            .field("renew_first", &self.renew_first)
            .finish()
    }
}

impl ServerAccess {
    /// A client for this server presenting this credential (renewing it when
    /// it is a stored session), carrying `template`'s non-credential headers
    /// (tenant, team, user attribution). The client knows every address of
    /// the entry ([`RestClient::addresses`]); its plain calls go to `url`, and
    /// a caller that walks the addresses (the account limits hub reader and
    /// sync worker, milestone AL49) addresses the others through it.
    pub fn rest_client(&self, template: AuthConfig) -> Result<RestClient> {
        let auth = AuthConfig {
            method: self.method.clone(),
            ..template
        };
        let client = RestClient::from_url(&self.url, auth)
            .with_context(|| format!("invalid REST base URL: {}", self.url))?
            .with_alternate_bases(&self.fallback_urls)
            .context("the server's fallback_urls")?;
        Ok(match self.renewal.clone() {
            Some(renewal) => client.with_credential_renewal_due(
                renewal as Arc<dyn CredentialRenewal>,
                self.renew_first,
            ),
            None => client,
        })
    }
}

impl ServerAccess {
    /// What identifies this server for a caller's per-server state (the
    /// account limits reader's outage, a cached client): the catalog name and
    /// every address in order, so an edited entry starts afresh. It holds
    /// addresses and is never shown or logged.
    pub fn identity(&self, name: &str) -> String {
        std::iter::once(name)
            .chain(std::iter::once(self.url.as_str()))
            .chain(self.fallback_urls.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Whether `value` is a raw `http(s)` URL rather than a catalog name.
fn is_http_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

/// Resolve `value` (`--server <NAME|URL>`, or a configured remote server) to
/// the server and the credential to present to it (see the module docs).
///
/// A catalog name that is not configured is an error that says how to
/// register it. A raw URL always resolves: an unreadable catalog only costs it
/// the catalog's API key, and an unreadable session store only its session
/// (both logged), because a URL names its server by itself.
pub fn resolve_server_access(value: &str, ctx: &ServerAccessContext) -> Result<ServerAccess> {
    let target = if is_http_url(value) {
        crate::login::resolve_named_server(value, &ctx.user_config_path, ctx.catalog_read)
            .unwrap_or_else(|error| {
                tracing::warn!("using {value} without its catalog entry: {error:#}");
                crate::login::LoginTarget {
                    url: value.to_string(),
                    api_key: None,
                    catalog_name: None,
                    fallback_urls: Vec::new(),
                    user_login_mode: false,
                    device_key_file: None,
                }
            })
    } else {
        crate::login::resolve_named_server(value, &ctx.user_config_path, ctx.catalog_read)?
    };
    let login_hint = target.catalog_name.clone().unwrap_or_else(|| target.url.clone());

    let store = ctx.credentials_dir.as_ref().and_then(|dir| {
        match SessionStore::load(&SessionStore::path_in(dir)) {
            Ok(store) => Some((dir.clone(), store)),
            Err(error) => {
                tracing::warn!("ignoring the unreadable session store: {error:#}");
                None
            }
        }
    });
    if let Some((dir, login)) = store
        .as_ref()
        .and_then(|(dir, store)| Some((dir, store.user_login_for_url(&target.url)?)))
    {
        // HUL-AREQ4: an ended login is the answer. Falling back to the
        // device session would run the call as the device, which is what
        // the user's login replaced.
        if !login.is_active() {
            anyhow::bail!(ah_rest_client::user_login_ended_message(&login_hint));
        }
        let expired = login.session.is_effectively_expired(chrono::Utc::now().timestamp());
        let renewal = Arc::new(StoredSessionRenewal::for_user_login(
            login.session.server.clone(),
            dir.clone(),
            login_hint,
        ));
        return Ok(ServerAccess {
            url: target.url,
            fallback_urls: target.fallback_urls,
            catalog_name: target.catalog_name,
            method: AuthMethod::bearer(login.session.access_token.clone()),
            renewal: Some(renewal),
            renew_first: expired,
        });
    }
    let stored = store.and_then(|(dir, store)| {
        store.find_for_url(&target.url).cloned().map(|entry| (dir, entry))
    });

    let (method, renewal, renew_first) = match (stored, target.api_key.clone()) {
        (Some((dir, entry)), _) => {
            let expired = entry.is_effectively_expired(chrono::Utc::now().timestamp());
            let renewal = Arc::new(StoredSessionRenewal::new(
                entry.server.clone(),
                dir,
                login_hint,
            ));
            (
                AuthMethod::bearer(entry.access_token),
                Some(renewal),
                expired,
            )
        }
        (None, Some(key)) => (AuthMethod::api_key(key), None, false),
        (None, None) => (AuthMethod::None, None, false),
    };
    Ok(ServerAccess {
        url: target.url,
        fallback_urls: target.fallback_urls,
        catalog_name: target.catalog_name,
        method,
        renewal,
        renew_first,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::login::session::{SessionEntry, SessionKind};

    struct Fixture {
        _dir: tempfile::TempDir,
        ctx: ServerAccessContext,
    }

    fn fixture(catalog: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        std::fs::write(&config, catalog).unwrap();
        let credentials = dir.path().join("credentials");
        Fixture {
            ctx: ServerAccessContext {
                user_config_path: config,
                credentials_dir: Some(credentials),
                catalog_read: CatalogRead::MigrateInlineKeys,
            },
            _dir: dir,
        }
    }

    fn store(ctx: &ServerAccessContext, server: &str, expires_at: i64) {
        let mut store = SessionStore::default();
        store.upsert(SessionEntry {
            server: server.to_string(),
            access_token: "at-stored".to_string(),
            refresh_token: "rt-stored".to_string(),
            access_token_expires_at: Some(expires_at),
            device_name: None,
            kind: Some(SessionKind::OssApiKey),
        });
        store
            .save(&SessionStore::path_in(
                ctx.credentials_dir.as_ref().unwrap(),
            ))
            .unwrap();
    }

    const CATALOG: &str = "[servers.hub]\nurl = \"http://127.0.0.1:39999\"\nauth_mode = \"api_key\"\napi_key = \"catalog-key\"\n";

    #[test]
    #[serial_test::parallel(env)]
    fn a_name_resolves_to_its_catalog_url_and_api_key() {
        let fx = fixture(CATALOG);
        let access = resolve_server_access("hub", &fx.ctx).expect("resolved");
        assert_eq!(access.url, "http://127.0.0.1:39999");
        assert_eq!(access.catalog_name.as_deref(), Some("hub"));
        assert_eq!(access.method, AuthMethod::api_key("catalog-key"));
        assert!(access.renewal.is_none());
        assert!(!format!("{access:?}").contains("catalog-key"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_stored_session_is_preferred_and_renewed_when_expired() {
        let fx = fixture(CATALOG);
        let future = chrono::Utc::now().timestamp() + 3600;
        store(&fx.ctx, "http://127.0.0.1:39999", future);
        let access = resolve_server_access("hub", &fx.ctx).expect("resolved");
        assert_eq!(access.method, AuthMethod::bearer("at-stored"));
        assert!(access.renewal.is_some());
        assert!(!access.renew_first);

        store(&fx.ctx, "http://127.0.0.1:39999", 1);
        let access = resolve_server_access("hub", &fx.ctx).expect("resolved");
        assert!(
            access.renew_first,
            "an expired session is renewed before use"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_url_matches_its_catalog_entry_and_its_stored_session() {
        let fx = fixture(CATALOG);
        let access = resolve_server_access("http://127.0.0.1:39999/", &fx.ctx).expect("resolved");
        assert_eq!(access.catalog_name.as_deref(), Some("hub"));
        assert_eq!(access.method, AuthMethod::api_key("catalog-key"));

        let raw = resolve_server_access("http://127.0.0.1:40000", &fx.ctx).expect("resolved");
        assert_eq!(raw.method, AuthMethod::None);
        assert!(raw.catalog_name.is_none());
    }

    /// Milestone AL49: an entry's `fallback_urls` reach the access (and the
    /// client's address set) when they share `url`'s scheme, port and path;
    /// one that does not makes the entry unusable, with an error that names
    /// the entry and no address (Self-Hosted-Fleet.md §3.10). The catalog
    /// loader does not check it (issue
    /// 2026-11-03-the-servers-catalog-loader-does-not-validate-fallback-urls).
    #[test]
    #[serial_test::parallel(env)]
    fn fallback_urls_reach_the_access_only_when_they_share_the_urls_shape() {
        let fx = fixture(
            "[servers.hub]\nurl = \"http://127.0.0.1:39999\"\n\
             fallback_urls = [\"http://127.0.0.2:39999\"]\n\
             auth_mode = \"api_key\"\napi_key = \"catalog-key\"\n",
        );
        let access = resolve_server_access("hub", &fx.ctx).expect("resolved");
        assert_eq!(access.fallback_urls, ["http://127.0.0.2:39999"]);
        let client = access.rest_client(AuthConfig::default()).expect("a client");
        assert_eq!(
            client.addresses(),
            ["http://127.0.0.1:39999/", "http://127.0.0.2:39999/"]
        );
        assert_ne!(access.identity("hub"), "hub\nhttp://127.0.0.1:39999");

        for other in [
            "https://127.0.0.2:39999",
            "http://127.0.0.2:40000",
            "http://127.0.0.2:39999/other",
        ] {
            let fx = fixture(&format!(
                "[servers.hub]\nurl = \"http://127.0.0.1:39999\"\nfallback_urls = [\"{other}\"]\n\
                 auth_mode = \"api_key\"\napi_key = \"catalog-key\"\n"
            ));
            let error = format!(
                "{:#}",
                resolve_server_access("hub", &fx.ctx).expect_err(other)
            );
            assert!(error.contains("server 'hub'"), "{error}");
            assert!(!error.contains("127.0.0"), "{error}");
        }
    }

    /// Hub-User-Login.md HUL-AREQ2, HUL-AREQ4: a user login wins over the
    /// device session of the same server; once it ended, resolving fails with
    /// the ended-login sentence rather than falling back to the device.
    #[test]
    #[serial_test::parallel(env)]
    fn a_user_login_is_preferred_and_an_ended_one_is_refused() {
        let fx = fixture(CATALOG);
        let future = chrono::Utc::now().timestamp() + 3600;
        store(&fx.ctx, "http://127.0.0.1:39999", future);
        let path = SessionStore::path_in(fx.ctx.credentials_dir.as_ref().unwrap());
        let login = |ended| crate::login::session::UserLogin {
            session: SessionEntry {
                server: "http://127.0.0.1:39999".to_string(),
                access_token: "at-user".to_string(),
                refresh_token: "ahul_x".to_string(),
                access_token_expires_at: Some(future),
                device_name: None,
                kind: Some(SessionKind::User),
            },
            login_id: "login-1".to_string(),
            user_id: None,
            granted_at: 0,
            ended,
        };
        SessionStore::update(&path, |store| store.upsert_user_login(login(None))).unwrap();
        let access = resolve_server_access("hub", &fx.ctx).expect("resolved");
        assert_eq!(access.method, AuthMethod::bearer("at-user"));
        assert!(access.renewal.is_some() && !access.renew_first);

        SessionStore::update(&path, |store| {
            store.upsert_user_login(login(Some(crate::login::session::EndedLogin {
                at: 1,
                reason: "login_revoked".to_string(),
            })))
        })
        .unwrap();
        let error = format!(
            "{:#}",
            resolve_server_access("hub", &fx.ctx).expect_err("ended")
        );
        assert_eq!(error, "user login for hub ended: run ah login --server hub");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_name_says_how_to_register_it() {
        let fx = fixture(CATALOG);
        let err = resolve_server_access("nope", &fx.ctx).expect_err("unknown");
        assert!(
            format!("{err:#}").contains("ah servers add nope"),
            "{err:#}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_url_survives_an_unreadable_catalog() {
        let fx = fixture("this is [not toml");
        let access = resolve_server_access("http://127.0.0.1:40001", &fx.ctx).expect("resolved");
        assert_eq!(access.url, "http://127.0.0.1:40001");
        assert!(resolve_server_access("hub", &fx.ctx).is_err());
    }
}

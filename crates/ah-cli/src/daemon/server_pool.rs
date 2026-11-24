// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's persistent upstream connection pool, wired to the CLI's
//! credential resolution (Federated-Remote-Daemon M1).
//!
//! The pool itself is [`ah_server::server_pool`]; it cannot see the CLI's
//! session store, so this module supplies its [`UpstreamResolver`]: a
//! `[servers.<name>]` entry resolves through
//! [`crate::server_access::resolve_server_access`] — the one resolution every
//! REST-backed command shares (Self-Hosted-Fleet.md §3.5) — to the session
//! `ah login` stored for that URL (renewed through its refresh token), else the
//! catalog's API key, plus the entry's `user_id` attribution.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_config_types::server::ServerEntry;
use ah_rest_client::{AuthConfig, CredentialRenewal};
use ah_server::server_pool::{
    ServerConnectionPool, ServerPoolConfig, UpstreamResolver, UpstreamTarget,
};
use tracing::warn;

use crate::server_access::{ServerAccessContext, resolve_server_access};

/// Resolves pool entries the way `--server <name>` resolves them.
pub struct ServerAccessResolver {
    ctx: ServerAccessContext,
}

impl ServerAccessResolver {
    /// Resolve against the catalog at `catalog_path` and the session store of
    /// `ctx`.
    pub fn new(mut ctx: ServerAccessContext, catalog_path: &Path) -> Self {
        // The pool reads the catalog from `catalog_path`
        // (`AH_SERVERS_CONFIG`, else the user config); the resolver must read
        // the same file, or a name could resolve to another entry's key.
        ctx.user_config_path = catalog_path.to_path_buf();
        // The daemon never writes the user configuration: an inline key is
        // migrated by the next `ah` command that loads the catalog
        // (RMODE-AREQ1), not here.
        Self {
            ctx: ctx.read_only(),
        }
    }
}

impl UpstreamResolver for ServerAccessResolver {
    fn resolve(&self, name: &str, entry: &ServerEntry) -> Result<UpstreamTarget, String> {
        let access = resolve_server_access(name, &self.ctx).map_err(|err| format!("{err:#}"))?;
        // The catalog may have changed between the pool's read and this one;
        // never present this entry's credential to another URL.
        if access.url.trim_end_matches('/') != entry.url.trim_end_matches('/') {
            return Err(format!(
                "server '{name}' changed while connecting; waiting for the catalog to settle"
            ));
        }
        Ok(UpstreamTarget {
            url: access.url,
            auth: AuthConfig {
                method: access.method,
                user_id: entry.user_id.clone(),
                ..AuthConfig::default()
            },
            renewal: access.renewal.map(|renewal| renewal as Arc<dyn CredentialRenewal>),
            renew_first: access.renew_first,
        })
    }
}

/// The daemon's pool: production tuning, credentials from `ctx`, the catalog
/// at `catalog_path`.
///
/// Nothing connects yet: the daemon first attaches its observers (the tray
/// aggregator), then calls [`start`].
pub fn build(ctx: ServerAccessContext, catalog_path: &Path) -> ServerConnectionPool {
    build_with_config(ctx, catalog_path, ServerPoolConfig::default())
}

/// [`build`] with `config` instead of the production tuning, for tests that
/// shorten the pool's intervals.
pub fn build_with_config(
    ctx: ServerAccessContext,
    catalog_path: &Path,
    config: ServerPoolConfig,
) -> ServerConnectionPool {
    ServerConnectionPool::new(
        config,
        Arc::new(ServerAccessResolver::new(ctx, catalog_path)),
    )
}

/// Connect to every enabled server in the catalog at `catalog_path` and keep
/// the pool in step with that file (its periodic re-read; `ah servers
/// add|remove` additionally reconciles at once through the `servers` config
/// reload). An unreadable or unparseable catalog leaves the pool empty and is
/// logged.
///
/// Must be called within a Tokio runtime.
pub fn start(pool: &ServerConnectionPool, catalog_path: PathBuf) {
    match read_catalog(&catalog_path) {
        Ok(catalog) => pool.reconcile(&catalog),
        Err(err) => warn!(
            path = %catalog_path.display(),
            error = %err,
            "upstream connection pool starts empty: the servers catalog cannot be loaded"
        ),
    }
    pool.watch_catalog_file(catalog_path);
}

/// The valid entries of the catalog at `path` (a missing file is empty).
fn read_catalog(path: &Path) -> Result<BTreeMap<String, ServerEntry>, String> {
    let body = match std::fs::read_to_string(path) {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
    };
    ah_server::server_pool::parse_valid_catalog(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_client::AuthMethod;

    fn catalog(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("config.toml");
        std::fs::write(&path, body).unwrap();
        path
    }

    fn entry(url: &str) -> ServerEntry {
        ServerEntry {
            fallback_urls: Vec::new(),
            url: url.to_string(),
            auth_mode: ah_config_types::server::ServerAuthMode::ApiKey,
            api_key: Some("catalog-key".to_string()),
            api_key_file: None,
            user_id: Some("operator".to_string()),
            enabled: true,
            ca_cert_file: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_entry_resolves_to_its_catalog_key_and_attribution() {
        let dir = tempfile::tempdir().unwrap();
        let path = catalog(
            dir.path(),
            "[servers.hub]\nurl = \"http://127.0.0.1:39998\"\nauth_mode = \"api_key\"\napi_key = \"catalog-key\"\nuser_id = \"operator\"\n",
        );
        let resolver = ServerAccessResolver::new(
            ServerAccessContext {
                user_config_path: PathBuf::from("/nonexistent"),
                credentials_dir: Some(dir.path().join("credentials")),
                catalog_read: crate::server_catalog::CatalogRead::MigrateInlineKeys,
            },
            &path,
        );
        let target = resolver.resolve("hub", &entry("http://127.0.0.1:39998")).expect("resolves");
        assert_eq!(target.url, "http://127.0.0.1:39998");
        assert_eq!(target.auth.method, AuthMethod::api_key("catalog-key"));
        assert_eq!(target.auth.user_id.as_deref(), Some("operator"));
        assert!(target.renewal.is_none());
        assert!(!format!("{target:?}").contains("catalog-key"));
        // RMODE-AREQ1: the daemon reads the catalog as it is, even when its
        // context would migrate; the next `ah` command moves the key.
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("api_key = \"catalog-key\""), "{content}");
        assert!(!dir.path().join("keys").exists());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_entry_whose_url_changed_underneath_is_not_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let path = catalog(
            dir.path(),
            "[servers.hub]\nurl = \"http://127.0.0.1:39997\"\nauth_mode = \"api_key\"\napi_key = \"catalog-key\"\n",
        );
        let resolver = ServerAccessResolver::new(
            ServerAccessContext {
                user_config_path: path.clone(),
                credentials_dir: None,
                catalog_read: crate::server_catalog::CatalogRead::MigrateInlineKeys,
            },
            &path,
        );
        let err = resolver.resolve("hub", &entry("http://127.0.0.1:39996")).expect_err("refused");
        assert!(err.contains("changed"), "{err}");
        assert!(!err.contains("catalog-key"), "{err}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_catalog_reader_skips_invalid_entries_and_treats_a_missing_file_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_catalog(&dir.path().join("absent.toml")).unwrap().is_empty());
        let path = catalog(
            dir.path(),
            "[servers.good]\nurl = \"http://127.0.0.1:39995\"\nauth_mode = \"header\"\n\n[servers.bad]\nurl = \"ftp://nowhere\"\nauth_mode = \"header\"\n",
        );
        let entries = read_catalog(&path).unwrap();
        assert_eq!(entries.keys().collect::<Vec<_>>(), vec!["good"]);
    }
}

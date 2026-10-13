// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah executors mint-token` — operator-side wrapper around
//! `POST /api/v1/executors/bootstrap-token` (Self-Hosted-Fleet M2).
//!
//! This is the operator ergonomics counterpart to the daemon's automatic
//! self-enrollment (Executor-Enrollment.md §2.4): instead of a human copying a
//! token out of a web UI, an operator runs one command against a named
//! `[servers.<name>]` catalog entry and gets back the single-use bootstrap
//! token plus the fleet QUIC URL to feed into `ah enroll install
//! --bootstrap-token <token> --fleet-url <url>` on the machine being enrolled
//! (Executor-Enrollment.md §2.3).
//!
//! Catalog resolution and authentication are shared with the rest of the
//! REST-backed CLI: an `api_key`/`api_key_file` entry authenticates with the
//! OSS `Authorization: ApiKey <key>` scheme, and any other entry falls back to
//! the bearer session `ah login` stored for that server's URL.

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use serde::Deserialize;

use crate::config::ConfigResult;
use crate::rest_cli::RestTargetArgs;

/// `POST /api/v1/executors/bootstrap-token`.
const BOOTSTRAP_TOKEN_PATH: &str = "/api/v1/executors/bootstrap-token";

/// Mint a single-use executor bootstrap token against a catalog server.
#[derive(Debug, Clone, Args)]
pub struct MintTokenArgs {
    /// The `[servers.<name>]` catalog entry to mint against (its URL and
    /// ApiKey/session credentials are resolved from the user config).
    #[arg(long = "server", value_name = "NAME")]
    pub server: String,

    /// Human-facing executor id to scope the capability to. Defaults to this
    /// host's hostname. The server namespaces it per tenant, so re-minting with
    /// the same id binds the same fleet row rather than creating a second one.
    #[arg(long = "executor-id", value_name = "ID")]
    pub executor_id: Option<String>,

    /// Capability lifetime. Accepts a plain number of seconds or an `Ns`/`Nm`/
    /// `Nh` suffix (e.g. `600`, `10m`, `15m`). The server clamps it to its own
    /// ≤15-minute budget. Defaults to the server's default when omitted.
    #[arg(long = "ttl", value_name = "DURATION")]
    pub ttl: Option<String>,

    /// Optional project scope recorded on the minted capability.
    #[arg(long = "project-id", value_name = "ID")]
    pub project_id: Option<String>,
}

/// Subset of `MintBootstrapTokenResponse` the CLI prints.
#[derive(Debug, Deserialize)]
struct MintResponse {
    executor_id: String,
    bootstrap_token: String,
    expires_at_unix: i64,
    fleet_url: String,
}

impl MintTokenArgs {
    pub async fn run(self, config: &ConfigResult, json: bool) -> Result<()> {
        let (base_url, api_key, bearer) = resolve_target(&self.server, config)?;

        let executor_id = match self.executor_id.as_deref().map(str::trim) {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => default_executor_id(),
        };
        let expires_in_seconds = self.ttl.as_deref().map(parse_ttl_seconds).transpose()?;

        let mut body = serde_json::json!({ "executor_id": executor_id });
        if let Some(ttl) = expires_in_seconds {
            body["expires_in_seconds"] = serde_json::json!(ttl);
        }
        if let Some(project_id) = self.project_id.as_deref().map(str::trim).filter(|p| !p.is_empty())
        {
            body["project_id"] = serde_json::json!(project_id);
        }

        let target = RestTargetArgs {
            api_key,
            bearer_token: bearer,
            ..Default::default()
        }
        .client_for_base_url(&base_url)
        .with_context(|| format!("connect to server '{}' ({base_url})", self.server))?;

        let resp: MintResponse = target
            .post_json(BOOTSTRAP_TOKEN_PATH, &body)
            .await
            .with_context(|| format!("mint an executor bootstrap token against '{}'", self.server))?;

        if json {
            crate::rest_cli::print_json(&serde_json::json!({
                "executor_id": resp.executor_id,
                "bootstrap_token": resp.bootstrap_token,
                "expires_at_unix": resp.expires_at_unix,
                "fleet_url": resp.fleet_url,
            }))?;
        } else {
            println!("bootstrap_token: {}", resp.bootstrap_token);
            println!("fleet_url:       {}", resp.fleet_url);
            println!("executor_id:     {}", resp.executor_id);
            println!("expires_at_unix: {}", resp.expires_at_unix);
            println!(
                "\nEnroll the target host with:\n  ah enroll install --remote-server {base_url} \
                 --fleet-url {} --bootstrap-token {}",
                resp.fleet_url, resp.bootstrap_token
            );
        }
        Ok(())
    }
}

/// Resolve `--server <name>` to `(base_url, api_key, bearer_token)`.
///
/// A `[servers.<name>]` catalog entry wins: an `api_key`/`api_key_file` entry
/// returns its key (ApiKey auth); any other entry returns the bearer session
/// `ah login` stored for its URL. A raw URL or an unknown name falls through to
/// [`crate::login::resolve_server`] and the session store.
fn resolve_target(
    server: &str,
    config: &ConfigResult,
) -> Result<(String, Option<String>, Option<String>)> {
    let catalog = crate::server_catalog::load_catalog(&config.paths.user).unwrap_or_default();
    if let Some(entry) = catalog.get(server) {
        let api_key = entry
            .resolve_api_key()
            .map_err(|err| anyhow!("server '{server}': {err}"))?;
        if api_key.is_some() {
            return Ok((entry.url.clone(), api_key, None));
        }
        let bearer = bearer_for_url(&entry.url, config);
        return Ok((entry.url.clone(), None, bearer));
    }

    let url = crate::login::resolve_server(Some(server), config)?;
    let bearer = bearer_for_url(&url, config);
    Ok((url, None, bearer))
}

/// The bearer access token `ah login` stored for `url`, if any.
fn bearer_for_url(url: &str, config: &ConfigResult) -> Option<String> {
    let dir = crate::login::credentials_dir(config).ok()?;
    let store = crate::login::session::SessionStore::load(
        &crate::login::session::SessionStore::path_in(&dir),
    )
    .ok()?;
    store.get(url).map(|entry| entry.access_token.clone())
}

/// This host's hostname as a default executor id, falling back to a random id
/// when the hostname is unreadable or not a legal id.
fn default_executor_id() -> String {
    let host = gethostname::gethostname().to_string_lossy().trim().to_string();
    let legal = !host.is_empty()
        && host.len() <= 96
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if legal {
        host
    } else {
        format!("executor-{}", uuid::Uuid::new_v4().simple())
    }
}

/// Parse a TTL as seconds or an `Ns`/`Nm`/`Nh` suffix.
fn parse_ttl_seconds(raw: &str) -> Result<u64> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("--ttl must not be empty");
    }
    let (digits, mult) = match raw.as_bytes().last() {
        Some(b's') => (&raw[..raw.len() - 1], 1),
        Some(b'm') => (&raw[..raw.len() - 1], 60),
        Some(b'h') => (&raw[..raw.len() - 1], 3600),
        Some(b) if b.is_ascii_digit() => (raw, 1),
        _ => bail!("--ttl '{raw}' must be seconds or end in 's', 'm' or 'h'"),
    };
    let value: u64 = digits
        .trim()
        .parse()
        .with_context(|| format!("--ttl '{raw}' is not a valid duration"))?;
    value
        .checked_mul(mult)
        .ok_or_else(|| anyhow!("--ttl '{raw}' is too large"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ttl_accepts_seconds_and_suffixes() {
        assert_eq!(parse_ttl_seconds("600").unwrap(), 600);
        assert_eq!(parse_ttl_seconds("600s").unwrap(), 600);
        assert_eq!(parse_ttl_seconds("10m").unwrap(), 600);
        assert_eq!(parse_ttl_seconds("1h").unwrap(), 3600);
        assert_eq!(parse_ttl_seconds(" 15m ").unwrap(), 900);
    }

    #[test]
    fn parse_ttl_rejects_garbage() {
        assert!(parse_ttl_seconds("").is_err());
        assert!(parse_ttl_seconds("abc").is_err());
        assert!(parse_ttl_seconds("10x").is_err());
    }

    #[test]
    fn default_executor_id_is_a_legal_id() {
        let id = default_executor_id();
        assert!(!id.is_empty() && id.len() <= 96);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
            "default executor id must be a legal server-side id: {id}"
        );
    }
}

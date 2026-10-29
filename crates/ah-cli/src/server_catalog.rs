// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

//! `ah servers add|list|remove` — the connected-servers catalog CLI
//! (Remote-Mode M3). `ah servers proxy ...` (the remote LLM proxy's
//! authority on a server) lives in [`crate::servers_proxy`].
//!
//! These commands manage the `[servers.<name>]` section of the workstation's
//! user config (`~/.config/agent-harbor/config.toml`). The local resident
//! daemon reads every enabled entry and maintains an authenticated control
//! connection to it (`specs/Remote-Mode.md` §3).
//!
//! Mutations (`add` / `remove`) go through the shared config writer
//! (`config_core::writer`): the new document is staged in a temp file next to
//! the file being replaced, `fsync`ed, then `rename`d over it — so a crash or a
//! concurrent reader never observes a truncated/torn config — and a
//! dotfiles-managed symlink is written *through* (its target is updated, the
//! link survives). A new file is created `0600`; an existing file keeps its
//! mode, except that it is narrowed to owner-only when an inline `api_key` is
//! about to be written into it.
//!
//! Secrets and managed configs: when the user config is a symlink (or sits in a
//! symlinked directory) it is assumed to live in a dotfiles checkout that may
//! be committed, so `add --api-key <key>` does **not** write the key inline. It
//! stores the key in `<config dir>/keys/<name>.apikey` (`0600`, directory
//! `0700`) — next to the *link*, not its target — and records `api_key_file`.
//! After a successful mutation the running local daemon is signalled via
//! `POST /api/v1/config/reload` with `subsystem: "servers"` so it re-reads the
//! catalog without a restart.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use toml_edit::{Document, Item, Table, value};

use ah_config_types::server::{ServerAuthMode, ServerEntry, parse_servers_catalog};
use ah_rest_api_contract::ConfigReloadRequest;

use crate::config::ConfigResult;

/// The stable subsystem name the daemon's `config/reload` dispatches on.
pub const SERVERS_SUBSYSTEM: &str = "servers";

const CONFIG_RELOAD_PATH: &str = "/api/v1/config/reload";

#[derive(Debug, Clone, Args)]
pub struct ServersArgs {
    #[command(subcommand)]
    pub command: ServersCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ServersCommand {
    /// Register a connected server under `[servers.<name>]`.
    Add {
        /// Short name for the server (the `[servers.<name>]` key).
        name: String,
        /// Base URL of the remote Agent Harbor server.
        url: String,
        /// OSS per-user API key (selects `auth_mode = "api_key"`). When the
        /// user config is a dotfiles-managed symlink the key is stored in
        /// `<config dir>/keys/<name>.apikey` instead of inline.
        #[arg(long = "api-key", conflicts_with = "api_key_file")]
        api_key: Option<String>,
        /// File holding the OSS per-user API key (selects `auth_mode =
        /// "api_key"`); recorded as `api_key_file`, read at use time.
        #[arg(long = "api-key-file", value_name = "PATH")]
        api_key_file: Option<PathBuf>,
        /// Cooperative user identity, sent as `X-User-Id` for attribution.
        #[arg(long = "user")]
        user: Option<String>,
        /// Explicit auth mode (`api_key`, `header`, or `oauth2`). Inferred from
        /// the presence of `--api-key` / `--api-key-file` when omitted.
        #[arg(long = "auth-mode")]
        auth_mode: Option<String>,
        /// Register the server but leave it disabled (daemon will not connect).
        #[arg(long = "disabled")]
        disabled: bool,
    },
    /// List every configured server as a table (name, URL, auth mode, enabled).
    List,
    /// Show the running daemon's connection to each enabled server (state,
    /// protocol, failures, last error), read over its control socket. Never
    /// starts a daemon; with no daemon running it says so and exits 0. With
    /// `--json` it prints `{"daemon": "running" | "not_running", "servers":
    /// [...]}` either way.
    Status,
    /// Remove `[servers.<name>]` from the catalog.
    Remove {
        /// Short name of the server to drop.
        name: String,
    },
    /// The remote LLM proxy's authority on a server: device tokens, device
    /// revocation, the proxy service token and the CA fingerprint report.
    Proxy(crate::servers_proxy::ServersProxyArgs),
}

impl ServersArgs {
    pub async fn run(self, config: &ConfigResult, json: bool) -> Result<()> {
        let config_path = user_config_path(config);
        match self.command {
            ServersCommand::Add {
                name,
                url,
                api_key,
                api_key_file,
                user,
                auth_mode,
                disabled,
            } => {
                let auth_mode = resolve_auth_mode(
                    auth_mode.as_deref(),
                    api_key.is_some() || api_key_file.is_some(),
                )?;
                let entry = ServerEntry {
                    url,
                    auth_mode,
                    api_key,
                    api_key_file: api_key_file.map(absolutize_key_file),
                    user_id: user,
                    enabled: !disabled,
                };
                refuse_pinned_server_write(&config.provenance, &name, "add")?;
                let reload = daemon_reload_base_url(config);
                let outcome = run_add(&config_path, &name, entry, reload.as_deref()).await?;
                if let Some(key_file) = &outcome.stored_key_file {
                    println!(
                        "{} is a dotfiles-managed symlink, so the API key was not written into \
                         it: stored in {} (mode 0600) and referenced as api_key_file",
                        config_path.display(),
                        key_file.display()
                    );
                }
                println!("Added server '{name}' to {}", config_path.display());
                Ok(())
            }
            ServersCommand::List => {
                let servers = load_user_catalog(&config_path)?;
                if json {
                    crate::rest_cli::print_json(&servers_list_json(&servers))?;
                } else {
                    print!("{}", format_servers_table(&servers));
                }
                Ok(())
            }
            ServersCommand::Status => {
                let rows = running_daemon_server_connections().await?;
                if json {
                    crate::rest_cli::print_json(&server_connections_json(rows.as_deref()))?;
                } else {
                    match rows {
                        Some(rows) => print!("{}", format_server_connections_table(&rows)),
                        None => println!("no daemon running: no upstream server connections"),
                    }
                }
                // Not running is an answer, not an error: exit 0 either way.
                Ok(())
            }
            ServersCommand::Remove { name } => {
                refuse_pinned_server_write(&config.provenance, &name, "remove")?;
                let reload = daemon_reload_base_url(config);
                run_remove(&config_path, &name, reload.as_deref()).await?;
                println!("Removed server '{name}' from {}", config_path.display());
                Ok(())
            }
            ServersCommand::Proxy(args) => args.run(config, json).await,
        }
    }
}

/// The running daemon's upstream connections (Federated-Remote-Daemon M1),
/// read over its control socket; `None` when no daemon is running. Never
/// spawns one: a status query must not bring up the thing it reports on.
async fn running_daemon_server_connections()
-> Result<Option<Vec<ah_server::server_pool::ServerConnectionStatus>>> {
    let pid_file_path = crate::daemon::resolve_active_pid_file_path();
    let control_sock = match crate::daemon::read_pid_file_opt(&pid_file_path) {
        Ok(Some(pid)) if crate::daemon::is_pid_alive(pid.pid) => pid.control_sock,
        _ => return Ok(None),
    };
    let mut stream: ah_ipc::BoxedIpcStream = match ah_ipc::connect(&control_sock).await {
        Ok(stream) => Box::new(stream),
        Err(_) => return Ok(None),
    };
    let rows = ah_server::rpc::client::server_connections_on_stream(&mut stream)
        .await
        .map_err(|err| anyhow::anyhow!("{err}"))
        .context("ask the daemon for its upstream server connections")?;
    Ok(Some(rows))
}

/// The `--json` document of [`ServersCommand::Status`]: the same shape whether
/// or not a daemon is running, so a script can always parse it.
///
/// ```json
/// {"daemon": "running", "servers": [{"name": "hub", "state": "online", ...}]}
/// {"daemon": "not_running", "servers": []}
/// ```
///
/// `rows` is `None` when no daemon is running; each row is a
/// [`ah_server::server_pool::ServerConnectionStatus`], which never carries a
/// credential.
pub fn server_connections_json(
    rows: Option<&[ah_server::server_pool::ServerConnectionStatus]>,
) -> serde_json::Value {
    match rows {
        Some(rows) => serde_json::json!({ "daemon": "running", "servers": rows }),
        None => serde_json::json!({ "daemon": "not_running", "servers": [] }),
    }
}

/// Render [`ServersCommand::Status`] rows as an aligned table.
pub fn format_server_connections_table(
    rows: &[ah_server::server_pool::ServerConnectionStatus],
) -> String {
    use ah_server::server_pool::ConnectionState;
    if rows.is_empty() {
        return "no enabled servers\n".to_string();
    }
    let cells: Vec<[String; 6]> = rows
        .iter()
        .map(|row| {
            [
                row.name.clone(),
                row.url.clone(),
                match row.state {
                    ConnectionState::Connecting => "connecting",
                    ConnectionState::Online => "online",
                    ConnectionState::Offline => "offline",
                }
                .to_string(),
                row.protocol.clone().unwrap_or_else(|| "-".to_string()),
                row.consecutive_failures.to_string(),
                row.last_error.clone().unwrap_or_else(|| "-".to_string()),
            ]
        })
        .collect();
    let header = ["NAME", "URL", "STATE", "PROTOCOL", "FAILURES", "LAST ERROR"];
    let mut widths = header.map(str::len);
    for row in &cells {
        for (width, cell) in widths.iter_mut().zip(row.iter()) {
            *width = (*width).max(cell.len());
        }
    }
    let mut out = String::new();
    let mut line = |cols: [&str; 6]| {
        let rendered: Vec<String> = cols
            .iter()
            .zip(widths.iter())
            .enumerate()
            .map(|(i, (col, width))| {
                if i + 1 == cols.len() {
                    col.to_string()
                } else {
                    format!("{col:<width$}")
                }
            })
            .collect();
        out.push_str(rendered.join("  ").trim_end());
        out.push('\n');
    };
    line(header);
    for row in &cells {
        line([&row[0], &row[1], &row[2], &row[3], &row[4], &row[5]]);
    }
    out
}

/// Refuse adding or removing `[servers.<name>]` in the user scope when a pin
/// bound below it covers that entry (`enforced = ["servers"]` in the system
/// file, say): the merge would discard the change, so reporting it done would
/// be the failure `specs/Configuration.md` §"Admin-enforced values" forbids.
fn refuse_pinned_server_write(
    provenance: &config_core::provenance::Provenance,
    name: &str,
    verb: &'static str,
) -> Result<()> {
    provenance.refuse_pinned_write(verb, &format!("servers.{name}"), config_core::Scope::User)?;
    Ok(())
}

/// The user-scope config file the catalog is written to.
fn user_config_path(config: &ConfigResult) -> PathBuf {
    if !config.paths.user.exists()
        && config.paths.user == config_core::paths::platform_user_config_path()
    {
        let xdg = config_core::paths::xdg_user_config_path();
        if xdg.exists() {
            return xdg;
        }
    }
    config.paths.user.clone()
}

/// Resolve the local daemon's REST base URL to signal, best-effort. Returns
/// `None` when no target can be resolved (the mutation still succeeds; the
/// signal is simply skipped).
fn daemon_reload_base_url(config: &ConfigResult) -> Option<String> {
    crate::rest_cli::RestTargetArgs::default()
        .client_or_local_daemon(&config.config)
        .ok()
        .map(|target| target.base_url().to_string())
}

/// Map the optional `--auth-mode` string (falling back to inference from
/// `--api-key`) onto a [`ServerAuthMode`].
fn resolve_auth_mode(explicit: Option<&str>, has_api_key: bool) -> Result<ServerAuthMode> {
    match explicit {
        Some("api_key") => Ok(ServerAuthMode::ApiKey),
        Some("header") => Ok(ServerAuthMode::Header),
        Some("oauth2") => Ok(ServerAuthMode::Oauth2),
        Some(other) => bail!("unknown auth mode '{other}'; expected api_key, header, or oauth2"),
        None if has_api_key => Ok(ServerAuthMode::ApiKey),
        None => Ok(ServerAuthMode::Header),
    }
}

/// What [`run_add`] did beyond writing the catalog entry.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AddOutcome {
    /// Set when an inline `--api-key` was diverted into a key file because the
    /// config is dotfiles-managed; the entry references it via `api_key_file`.
    pub stored_key_file: Option<PathBuf>,
}

/// Add or replace `[servers.<name>]`, then signal the daemon reload (best-effort).
///
/// An inline API key is never written into a managed (symlinked) config: it is
/// moved into `<config dir>/keys/<name>.apikey` first (see the module docs).
/// A referenced key file must already resolve to a key, so a typo surfaces
/// here rather than as a server that silently never authenticates.
pub async fn run_add(
    config_path: &Path,
    name: &str,
    mut entry: ServerEntry,
    reload_base_url: Option<&str>,
) -> Result<AddOutcome> {
    if name.trim().is_empty() {
        bail!("server name must not be empty");
    }
    entry.validate().map_err(|err| anyhow!("invalid server '{name}': {err}"))?;
    // Stricter URL check than the schema-level prefix test: reject anything the
    // daemon could not actually dial.
    url::Url::parse(entry.url.trim())
        .map_err(|err| anyhow!("invalid server url '{}': {err}", entry.url))?;

    let mut outcome = AddOutcome::default();
    if entry.api_key_file.is_some() {
        match entry
            .resolve_api_key()
            .map_err(|err| anyhow!("invalid server '{name}': {err}"))?
        {
            Some(_) => {}
            None => bail!("invalid server '{name}': the api key file is empty"),
        }
    } else if entry.api_key.is_some() && config_core::writer::is_managed_path(config_path) {
        let key = entry.api_key.take().unwrap_or_default();
        let key_file = store_api_key_file(config_path, name, &key)?;
        entry.api_key_file = Some(key_file.clone());
        outcome.stored_key_file = Some(key_file);
    }

    write_server_entry(config_path, name, &entry)?;
    signal_reload_best_effort(reload_base_url).await;
    Ok(outcome)
}

/// A relative `--api-key-file` is resolved against the current directory now:
/// the daemon reading the catalog later runs elsewhere. `~/...` is kept
/// verbatim (it is expanded at use time) so the catalog stays portable.
fn absolutize_key_file(path: PathBuf) -> PathBuf {
    if path.is_absolute() || path.starts_with("~") {
        return path;
    }
    std::path::absolute(&path).unwrap_or(path)
}

/// Write `key` to `<dir of config_path>/keys/<name>.apikey` (`0600`, directory
/// created `0700`) and return the file's path.
///
/// The directory is the *link's* (e.g. `~/.config/agent-harbor`), never the
/// resolved target's — the target lives in the dotfiles checkout the key must
/// stay out of. If the link's directory is itself a symlink (GNU stow folded
/// it into the checkout), `keys/` would land in the checkout too, so that case
/// is refused with a pointer to `--api-key-file`.
fn store_api_key_file(config_path: &Path, name: &str, key: &str) -> Result<PathBuf> {
    let valid_name = !name.starts_with('.')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'));
    if !valid_name {
        bail!(
            "server name '{name}' cannot be used as a key file name; use letters, digits, \
             '-', '_' or '.', or pass --api-key-file"
        );
    }
    let dir = config_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
        bail!(
            "{} is a symlinked (dotfiles-managed) directory, so a key file stored there would \
             land in the managed tree; write the key to a file outside it and pass \
             --api-key-file <path>",
            dir.display()
        );
    }
    let keys_dir = dir.join("keys");
    if !keys_dir.exists() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder
            .create(&keys_dir)
            .with_context(|| format!("failed to create key directory '{}'", keys_dir.display()))?;
    }
    let key_file = keys_dir.join(format!("{name}.apikey"));
    config_core::writer::write_text_atomically_with(
        &key_file,
        &format!("{}\n", key.trim()),
        &config_core::writer::AtomicWriteOptions {
            new_file_mode: Some(0o600),
            private: true,
        },
    )
    .with_context(|| format!("failed to store the API key in '{}'", key_file.display()))?;
    Ok(key_file)
}

/// Remove `[servers.<name>]`, then signal the daemon reload (best-effort).
pub async fn run_remove(
    config_path: &Path,
    name: &str,
    reload_base_url: Option<&str>,
) -> Result<()> {
    remove_server_entry(config_path, name)?;
    signal_reload_best_effort(reload_base_url).await;
    Ok(())
}

/// Load the catalog from `config_path` (empty when the file is absent).
pub fn load_catalog(config_path: &Path) -> Result<std::collections::BTreeMap<String, ServerEntry>> {
    if !config_path.exists() {
        return Ok(Default::default());
    }
    let content = std::fs::read_to_string(config_path)
        .with_context(|| format!("failed to read config '{}'", config_path.display()))?;
    parse_servers_catalog(&content).map_err(|err| anyhow!(err))
}

/// Load the user's server catalog from `config_path`, falling back to the XDG
/// user config path (`~/.config/agent-harbor/config.toml`) when `config_path`
/// is the platform default and does not exist on disk (e.g. macOS with a
/// dotfiles-stowed `~/.config/agent-harbor/config.toml`).
pub fn load_user_catalog(
    config_path: &Path,
) -> Result<std::collections::BTreeMap<String, ServerEntry>> {
    if config_path.exists() {
        return load_catalog(config_path);
    }
    if config_path == config_core::paths::platform_user_config_path() {
        let xdg = config_core::paths::xdg_user_config_path();
        if xdg.exists() {
            return load_catalog(&xdg);
        }
    }
    Ok(Default::default())
}

/// Render only catalog metadata. `ServerEntry` also serializes secrets
/// for persistence, so it must never be serialized directly to command output.
fn servers_list_json(
    servers: &std::collections::BTreeMap<String, ServerEntry>,
) -> serde_json::Value {
    #[derive(serde::Serialize)]
    struct ListedServer<'a> {
        url: &'a str,
        auth_mode: ServerAuthMode,
        #[serde(skip_serializing_if = "Option::is_none")]
        user_id: Option<&'a str>,
        enabled: bool,
    }

    let servers: std::collections::BTreeMap<_, _> = servers
        .iter()
        .map(|(name, entry)| {
            (
                name,
                ListedServer {
                    url: &entry.url,
                    auth_mode: entry.auth_mode,
                    user_id: entry.user_id.as_deref(),
                    enabled: entry.enabled,
                },
            )
        })
        .collect();
    serde_json::json!({ "servers": servers })
}

/// Render the catalog as a plain aligned table.
pub fn format_servers_table(servers: &std::collections::BTreeMap<String, ServerEntry>) -> String {
    if servers.is_empty() {
        return "No servers configured.\n".to_string();
    }
    let name_w = servers.keys().map(|n| n.len()).max().unwrap_or(4).max(4);
    let url_w = servers.values().map(|s| s.url.len()).max().unwrap_or(3).max(3);
    let mut out = String::new();
    out.push_str(&format!(
        "{:<name_w$}  {:<url_w$}  {:<8}  {}\n",
        "NAME",
        "URL",
        "AUTH",
        "ENABLED",
        name_w = name_w,
        url_w = url_w,
    ));
    for (name, entry) in servers {
        out.push_str(&format!(
            "{:<name_w$}  {:<url_w$}  {:<8}  {}\n",
            name,
            entry.url,
            entry.auth_mode.as_str(),
            entry.enabled,
            name_w = name_w,
            url_w = url_w,
        ));
    }
    out
}

/// Signal `POST /api/v1/config/reload {"subsystems":["servers"]}` to `base_url`.
pub async fn signal_servers_reload(base_url: &str) -> Result<()> {
    let target = crate::rest_cli::RestTargetArgs::default().client_for_base_url(base_url)?;
    let body = ConfigReloadRequest {
        subsystems: Some(vec![SERVERS_SUBSYSTEM.to_string()]),
    };
    let _resp: serde_json::Value = target.post_json(CONFIG_RELOAD_PATH, &body).await?;
    Ok(())
}

async fn signal_reload_best_effort(reload_base_url: Option<&str>) {
    let Some(base) = reload_base_url else {
        return;
    };
    if let Err(err) = signal_servers_reload(base).await {
        tracing::warn!(
            error = %format!("{err:#}"),
            "ah servers: could not signal the local daemon to reload the servers catalog"
        );
    }
}

/// Insert/replace `[servers.<name>]` in the TOML document at `path`, preserving
/// every other key, comment, and formatting. Commits through the shared
/// compare-and-swap writer (see the module docs for the permission and symlink
/// rules), so a concurrent edit of the file is kept.
fn write_server_entry(path: &Path, name: &str, entry: &ServerEntry) -> Result<()> {
    let edit = |doc: &mut Document| -> Result<()> {
        if doc.get("servers").is_none() {
            let mut servers = Table::new();
            // Implicit so we never emit a bare `[servers]` header above the
            // `[servers.<name>]` sub-tables.
            servers.set_implicit(true);
            doc.insert("servers", Item::Table(servers));
        }
        let servers = doc
            .get_mut("servers")
            .and_then(Item::as_table_mut)
            .ok_or_else(|| anyhow!("config key `servers` is not a table"))?;
        servers.set_implicit(true);

        let mut table = Table::new();
        table["url"] = value(entry.url.trim());
        table["auth_mode"] = value(entry.auth_mode.as_str());
        if let Some(api_key) = &entry.api_key {
            table["api_key"] = value(api_key.as_str());
        }
        if let Some(api_key_file) = &entry.api_key_file {
            table["api_key_file"] = value(api_key_file.to_string_lossy().as_ref());
        }
        if let Some(user_id) = &entry.user_id {
            table["user_id"] = value(user_id.as_str());
        }
        table["enabled"] = value(entry.enabled);
        // A replaced entry keeps the comment lines above its header.
        match servers.get_mut(name) {
            Some(Item::Table(existing)) => {
                *table.decor_mut() = existing.decor().clone();
                if let Some(position) = existing.position() {
                    table.set_position(position);
                }
                *existing = table;
            }
            _ => {
                servers.insert(name, Item::Table(table));
            }
        }
        Ok(())
    };
    write_catalog_document(path, &edit, entry.api_key.is_some())
}

/// Remove `[servers.<name>]` from the document at `path`, atomically.
fn remove_server_entry(path: &Path, name: &str) -> Result<()> {
    if !path.exists() {
        bail!("configuration file '{}' does not exist", path.display());
    }
    let edit = |doc: &mut Document| -> Result<()> {
        let removed = doc
            .get_mut("servers")
            .and_then(Item::as_table_mut)
            .and_then(|servers| servers.remove(name))
            .is_some();
        if !removed {
            bail!("server '{name}' is not configured in {}", path.display());
        }
        Ok(())
    };
    write_catalog_document(path, &edit, false)
}

/// Commit `edit` of the catalog document through the shared compare-and-swap
/// config writer. A parse error names the file and offset only: a TOML error
/// renders source text, which can hold an inline `api_key`.
///
/// A new file is created `0600` (it may come to hold a secret). An existing
/// file keeps its mode — a config tracked in a dotfiles checkout must not have
/// its permissions churned — unless `holds_inline_secret`, in which case it is
/// narrowed to owner-only, since an inline `api_key` is secret credential
/// material. (Inline keys are only ever written into unmanaged configs; see
/// [`run_add`].)
fn write_catalog_document(
    path: &Path,
    edit: &dyn Fn(&mut Document) -> Result<()>,
    holds_inline_secret: bool,
) -> Result<()> {
    config_core::writer::edit_config_cas(
        path,
        edit,
        &config_core::writer::CasOptions {
            atomic: config_core::writer::AtomicWriteOptions {
                new_file_mode: Some(0o600),
                private: holds_inline_secret,
            },
            ..Default::default()
        },
    )
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Federated-Remote-Daemon M1: `ah servers status` renders one aligned
    /// row per pooled server, with `-` for what is not known yet.
    #[test]
    #[serial_test::parallel(env)]
    fn server_connections_table_renders_state_protocol_and_failures() {
        use ah_server::server_pool::{ConnectionState, ServerConnectionStatus};
        assert_eq!(format_server_connections_table(&[]), "no enabled servers\n");
        let row = |name: &str, state, protocol: Option<&str>, failures, error: Option<&str>| {
            ServerConnectionStatus {
                name: name.to_string(),
                url: format!("http://127.0.0.1:1/{name}"),
                state,
                protocol: protocol.map(str::to_string),
                stream: protocol.is_some(),
                online_since: None,
                last_seen: None,
                probe_rtt_ms: None,
                consecutive_failures: failures,
                next_retry_ms: None,
                connects: 0,
                last_failure: None,
                last_error: error.map(str::to_string),
            }
        };
        let table = format_server_connections_table(&[
            row("hub", ConnectionState::Online, Some("HTTP/2"), 0, None),
            row(
                "lab",
                ConnectionState::Offline,
                None,
                3,
                Some("connection failed"),
            ),
        ]);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3, "{table}");
        assert!(lines[0].starts_with("NAME"), "{table}");
        assert!(
            lines[1].contains("online") && lines[1].contains("HTTP/2"),
            "{table}"
        );
        assert!(
            lines[2].contains("offline") && lines[2].ends_with("connection failed"),
            "{table}"
        );
        // Columns line up.
        assert_eq!(
            lines[1].find("http://"),
            lines[2].find("http://"),
            "{table}"
        );
    }

    /// `ah servers status --json` prints one document shape whether or not a
    /// daemon is running: `daemon` says which, `servers` holds the rows (none
    /// without a daemon).
    #[test]
    #[serial_test::parallel(env)]
    fn server_connections_json_has_one_shape_with_and_without_a_daemon() {
        use ah_server::server_pool::{ConnectionState, ServerConnectionStatus};
        assert_eq!(
            server_connections_json(None),
            serde_json::json!({ "daemon": "not_running", "servers": [] })
        );
        assert_eq!(
            server_connections_json(Some(&[])),
            serde_json::json!({ "daemon": "running", "servers": [] })
        );
        let row = ServerConnectionStatus {
            name: "hub".to_string(),
            url: "http://127.0.0.1:1".to_string(),
            state: ConnectionState::Online,
            protocol: Some("HTTP/2".to_string()),
            stream: true,
            online_since: None,
            last_seen: None,
            probe_rtt_ms: Some(3),
            consecutive_failures: 0,
            next_retry_ms: None,
            connects: 1,
            last_failure: None,
            last_error: None,
        };
        let running = server_connections_json(Some(std::slice::from_ref(&row)));
        assert_eq!(running["daemon"], "running");
        assert_eq!(running["servers"][0]["name"], "hub");
        assert_eq!(running["servers"][0]["state"], "online");
        assert_eq!(
            running["servers"][0],
            serde_json::to_value(&row).unwrap(),
            "rows are the control socket's rows, unchanged"
        );
    }

    /// `ah servers add|remove` refuse an entry a pin below the user scope
    /// covers — a pin on the whole `servers` table or on the entry — naming
    /// the pin, and let any other entry through. Before, they wrote the user
    /// file and reported success for an entry the merge discarded.
    #[test]
    #[serial_test::parallel(env)]
    fn servers_add_and_remove_refuse_an_entry_a_lower_pin_covers() {
        let mut pins = config_core::provenance::Provenance::default();
        pins.pinned_by.insert("servers".to_owned(), config_core::Scope::System);
        let error = refuse_pinned_server_write(&pins, "corp", "add").expect_err("refused");
        assert_eq!(
            error.to_string(),
            "Cannot add 'servers.corp' in user scope: it is enforced by the system scope's pin \
             on 'servers', which a user value cannot override"
        );

        let mut pins = config_core::provenance::Provenance::default();
        pins.pinned_by.insert("servers.corp".to_owned(), config_core::Scope::DbOrg);
        let error = refuse_pinned_server_write(&pins, "corp", "remove").expect_err("refused");
        assert!(
            error.to_string().starts_with("Cannot remove 'servers.corp' in user scope"),
            "{error}"
        );
        refuse_pinned_server_write(&pins, "other", "add").expect("an unpinned entry is writable");
        // A pin the user scope itself bound does not refuse the user's write.
        let mut pins = config_core::provenance::Provenance::default();
        pins.pinned_by.insert("servers".to_owned(), config_core::Scope::User);
        refuse_pinned_server_write(&pins, "corp", "add").expect("a user pin binds only above");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn servers_list_json_omits_credentials() {
        let log = ah_credentials::test_utils::TestLog::new(&format!(
            "servers_list_json_omits_credentials-{}",
            uuid::Uuid::now_v7()
        ));
        let keys = [
            "sk-proj-reviewfixture-7c94f08cb49c4c5bb07974bf9179366a",
            "ghp_0123456789abcdefghijklmnopqrstuvwxyzABCD",
        ];
        let servers = keys
            .iter()
            .enumerate()
            .map(|(index, key)| {
                (
                    format!("server-{index}"),
                    api_key_entry("https://harbor.example", key),
                )
            })
            .collect();
        let listing = servers_list_json(&servers);
        let output = serde_json::to_string_pretty(&listing).unwrap();
        log.append(&output);
        for (index, key) in keys.iter().enumerate() {
            assert!(
                !output.contains(key),
                "listing disclosed a server credential"
            );
            let entry = &listing["servers"][format!("server-{index}")];
            assert!(
                entry.get("api_key").is_none() && entry.get("api_key_file").is_none(),
                "listing must contain metadata only"
            );
            assert_eq!(entry["url"], "https://harbor.example");
            assert_eq!(entry["auth_mode"], "api_key");
            assert_eq!(entry["user_id"], "alice");
            assert_eq!(entry["enabled"], true);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn catalog_edit_errors_omit_secret_source_text() {
        let log = ah_credentials::test_utils::TestLog::new(&format!(
            "catalog_edit_errors_omit_secret_source_text-{}",
            uuid::Uuid::now_v7()
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for secret in [
            "sk-proj-reviewfixture-7c94f08cb49c4c5bb07974bf9179366a",
            "ghp_0123456789abcdefghijklmnopqrstuvwxyzABCD",
        ] {
            let contents = format!("[servers.dev]\napi_key = \"{secret}\" trailing-garbage\n");
            std::fs::write(&path, &contents).unwrap();
            let error = remove_server_entry(&path, "dev").unwrap_err();
            for rendered in [format!("{error:#}"), format!("{error:?}")] {
                log.append(&rendered);
                assert!(
                    !rendered.contains(secret),
                    "catalog editor disclosed a secret in its error chain"
                );
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
        }
    }

    fn api_key_entry(url: &str, key: &str) -> ServerEntry {
        ServerEntry {
            url: url.to_string(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some(key.to_string()),
            api_key_file: None,
            user_id: Some("alice".to_string()),
            enabled: true,
        }
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// Self-Hosted-Fleet M9: `ah servers add` and `remove` commit through the
    /// compare-and-swap writer. An edit made in an editor inside the race
    /// window is kept, the entry is re-applied on top of it, and comments and
    /// unrelated keys survive both writes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_servers_add_remove_keep_a_concurrent_edit_and_comments() {
        let log = ah_credentials::test_utils::TestLog::new(&format!(
            "servers_add_remove_keep_concurrent_edit-{}",
            uuid::Uuid::now_v7()
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# my agent-harbor config\nui = \"tui\" # the dashboard\n\n# the old hub\n\
             [servers.old]\nurl = \"https://old.example.test\"\nauth_mode = \"header\"\nuser_id = \"alice\"\n",
        )
        .unwrap();

        config_core::writer::test_hooks::with_external_edit_before_publish(
            |target| {
                let mut text = std::fs::read_to_string(target).unwrap();
                text.push_str("\n# typed in an editor\n[editor]\ntheirs = true\n");
                std::fs::write(target, text).unwrap();
            },
            || {
                write_server_entry(
                    &path,
                    "dev",
                    &api_key_entry("https://dev.example.test", "secret"),
                )
            },
        )
        .expect("add");
        let content = std::fs::read_to_string(&path).unwrap();
        log.append(&content);
        for kept in [
            "# my agent-harbor config",
            "ui = \"tui\" # the dashboard",
            "# the old hub",
            "# typed in an editor",
            "theirs = true",
        ] {
            assert!(
                content.contains(kept),
                "lost `{kept}`; log: {}",
                log.path().display()
            );
        }
        let catalog = parse_servers_catalog(&content).unwrap();
        assert!(catalog.contains_key("dev") && catalog.contains_key("old"));

        remove_server_entry(&path, "dev").expect("remove");
        let content = std::fs::read_to_string(&path).unwrap();
        log.append(&content);
        assert!(!content.contains("[servers.dev]"), "{content}");
        assert!(
            content.contains("# the old hub") && content.contains("# typed in an editor"),
            "{content}"
        );
    }

    /// `ah servers add` writes `[servers.<name>]` with `0600` permissions,
    /// preserves an existing comment, and — the atomicity guarantee — never
    /// exposes a torn/partial file even under a concurrent reader hammering the
    /// path across many rewrites.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_servers_add_persists_server_entry_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# my agent-harbor config\nui = \"tui\"\n").unwrap();

        run_add(
            &path,
            "dev",
            api_key_entry("https://dev.harbor.corp", "secret"),
            None,
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        // The `[servers.dev]` section landed with the expected fields.
        let catalog = parse_servers_catalog(&content).unwrap();
        let dev = catalog.get("dev").expect("servers.dev present");
        assert_eq!(dev.url, "https://dev.harbor.corp");
        assert_eq!(dev.auth_mode, ServerAuthMode::ApiKey);
        assert_eq!(dev.api_key.as_deref(), Some("secret"));
        assert!(dev.enabled);
        // Pre-existing comment + unrelated key survived (toml_edit preservation).
        assert!(
            content.contains("# my agent-harbor config"),
            "existing comment must be preserved, got:\n{content}"
        );
        assert!(content.contains("ui = \"tui\""));
        // 0600 permissions on the secret-bearing file.
        #[cfg(unix)]
        assert_eq!(mode_of(&path), 0o600, "servers config must be 0600");

        // Atomicity: a reader looping over the file while it is rewritten many
        // times must ALWAYS see a complete, parseable TOML document — never a
        // truncated one. temp+rename guarantees this; a plain in-place
        // `fs::write` would let the reader observe a torn file.
        let reader_path = path.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_reader = stop.clone();
        let torn = Arc::new(Mutex::new(Vec::<String>::new()));
        let torn_reader = torn.clone();
        let reader = std::thread::spawn(move || {
            let mut reads = 0u64;
            while !stop_reader.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(text) = std::fs::read_to_string(&reader_path) {
                    reads += 1;
                    if text.parse::<Document>().is_err() {
                        torn_reader.lock().unwrap().push(text);
                    }
                }
            }
            reads
        });

        for i in 0..200 {
            let name = format!("srv{i}");
            run_add(
                &path,
                &name,
                api_key_entry(&format!("https://s{i}.example.com"), "k"),
                None,
            )
            .await
            .unwrap();
            run_remove(&path, &name, None).await.unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _reads = reader.join().unwrap();

        let torn = torn.lock().unwrap();
        assert!(
            torn.is_empty(),
            "reader observed {} torn/partial config file(s); write was not atomic",
            torn.len()
        );
        // No stray temp files left behind by the atomic writer.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "atomic writer left temp files behind");
    }

    /// `ah servers list` surfaces every configured entry.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_servers_list_displays_all_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        run_add(
            &path,
            "work-server",
            api_key_entry("https://harbor.internal.corp", "sk-alice"),
            None,
        )
        .await
        .unwrap();
        run_add(
            &path,
            "home-lab",
            ServerEntry {
                url: "http://192.168.1.100:4000".to_string(),
                auth_mode: ServerAuthMode::Header,
                api_key: None,
                api_key_file: None,
                user_id: Some("alice".to_string()),
                enabled: true,
            },
            None,
        )
        .await
        .unwrap();

        let catalog = load_catalog(&path).unwrap();
        assert_eq!(catalog.len(), 2);
        assert!(catalog.contains_key("work-server"));
        assert!(catalog.contains_key("home-lab"));

        let table = format_servers_table(&catalog);
        assert!(table.contains("work-server"));
        assert!(table.contains("https://harbor.internal.corp"));
        assert!(table.contains("api_key"));
        assert!(table.contains("home-lab"));
        assert!(table.contains("http://192.168.1.100:4000"));
        assert!(table.contains("header"));
    }

    /// `ah servers remove` drops exactly the named entry and leaves the rest.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_servers_remove_drops_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        run_add(
            &path,
            "dev",
            api_key_entry("https://dev.harbor.corp", "secret"),
            None,
        )
        .await
        .unwrap();
        run_add(
            &path,
            "prod",
            api_key_entry("https://prod.harbor.corp", "secret2"),
            None,
        )
        .await
        .unwrap();

        run_remove(&path, "dev", None).await.unwrap();

        let catalog = load_catalog(&path).unwrap();
        assert!(!catalog.contains_key("dev"), "dev must be removed");
        assert!(catalog.contains_key("prod"), "prod must remain");

        // Removing a missing server is an error, not a silent success.
        assert!(run_remove(&path, "nope", None).await.is_err());
    }

    /// A catalog mutation signals the local daemon via
    /// `POST /api/v1/config/reload {"subsystems":["servers"]}`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_servers_mutations_signal_daemon_reload() {
        use axum::{Json, Router, extract::State, routing::post};

        // A mock daemon that records the reload requests it receives.
        type Recorded = Arc<Mutex<Vec<ConfigReloadRequest>>>;
        let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));

        async fn reload(
            State(recorded): State<Recorded>,
            Json(req): Json<ConfigReloadRequest>,
        ) -> Json<serde_json::Value> {
            recorded.lock().unwrap().push(req);
            Json(serde_json::json!({ "subsystems": {} }))
        }

        let app = Router::new()
            .route(CONFIG_RELOAD_PATH, post(reload))
            .with_state(recorded.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let base_url = format!("http://{addr}");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        // `add` must signal the reload against the local daemon.
        run_add(
            &path,
            "dev",
            api_key_entry("https://dev.harbor.corp", "secret"),
            Some(&base_url),
        )
        .await
        .unwrap();

        // `remove` must signal too.
        run_remove(&path, "dev", Some(&base_url)).await.unwrap();

        let seen = recorded.lock().unwrap();
        assert_eq!(seen.len(), 2, "both add and remove must signal the daemon");
        for req in seen.iter() {
            assert_eq!(
                req.subsystems.as_deref(),
                Some(&[SERVERS_SUBSYSTEM.to_string()][..]),
                "reload must target the servers subsystem"
            );
        }
        drop(seen);
        server.abort();
    }

    fn key_file_entry(url: &str, key_file: &Path) -> ServerEntry {
        ServerEntry {
            url: url.to_string(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: None,
            api_key_file: Some(key_file.to_path_buf()),
            user_id: None,
            enabled: true,
        }
    }

    #[cfg(unix)]
    fn is_symlink(path: &Path) -> bool {
        std::fs::symlink_metadata(path).unwrap().file_type().is_symlink()
    }

    /// `ah servers add --api-key-file <path>` records the reference (no inline
    /// key), and the entry resolves the key from the file.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn add_with_api_key_file_records_the_reference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let key_file = dir.path().join("dev.key");
        std::fs::write(&key_file, "file-secret\n").unwrap();

        let outcome = run_add(
            &path,
            "dev",
            key_file_entry("https://dev.example", &key_file),
            None,
        )
        .await
        .unwrap();
        assert_eq!(outcome.stored_key_file, None);

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("api_key_file"), "{content}");
        assert!(
            !content.contains("file-secret"),
            "the key must not be inlined"
        );
        let dev = load_catalog(&path).unwrap().remove("dev").unwrap();
        assert_eq!(dev.api_key, None);
        assert_eq!(
            dev.resolve_api_key().unwrap().as_deref(),
            Some("file-secret")
        );
        let table = format_servers_table(&load_catalog(&path).unwrap());
        assert!(!table.contains("file-secret") && !table.contains("dev.key"));
    }

    /// A key file that does not exist (or is empty) is rejected at add time.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn add_with_missing_or_empty_api_key_file_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let missing = dir.path().join("missing.key");
        let err = run_add(
            &path,
            "dev",
            key_file_entry("https://dev.example", &missing),
            None,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("missing.key"), "{err:#}");
        let empty = dir.path().join("empty.key");
        std::fs::write(&empty, "\n").unwrap();
        assert!(
            run_add(
                &path,
                "dev",
                key_file_entry("https://dev.example", &empty),
                None
            )
            .await
            .is_err()
        );
        assert!(!path.exists(), "a rejected add must not write the config");
    }

    /// Inline `--api-key` into a dotfiles-managed (symlinked) config: the key
    /// goes to `<link dir>/keys/<name>.apikey` (0600, dir 0700), the config
    /// target records `api_key_file` and never the secret, and the link stays.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn add_inline_key_into_symlinked_config_stores_a_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();
        let source = dotfiles.join("config.toml");
        std::fs::write(&source, "# tracked in git\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let config_dir = dir.path().join("home/.config/agent-harbor");
        std::fs::create_dir_all(&config_dir).unwrap();
        let link = config_dir.join("config.toml");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        let secret = "sk-inline-secret-0123456789";

        let outcome = run_add(
            &link,
            "dev",
            api_key_entry("https://dev.example", secret),
            None,
        )
        .await
        .unwrap();

        let key_file = config_dir.join("keys").join("dev.apikey");
        assert_eq!(outcome.stored_key_file.as_deref(), Some(key_file.as_path()));
        assert!(is_symlink(&link), "the config symlink must survive");
        let content = std::fs::read_to_string(&source).unwrap();
        assert!(
            !content.contains(secret),
            "secret leaked into the managed config"
        );
        assert!(content.contains("api_key_file") && content.contains("# tracked in git"));
        assert_eq!(
            mode_of(&source),
            0o644,
            "a managed file's mode must not change"
        );
        assert_eq!(
            std::fs::read_to_string(&key_file).unwrap(),
            format!("{secret}\n")
        );
        assert_eq!(mode_of(&key_file), 0o600);
        assert_eq!(mode_of(&config_dir.join("keys")), 0o700);
        assert!(
            !dotfiles.join("keys").exists(),
            "keys must not land beside the target"
        );
        let dev = load_catalog(&link).unwrap().remove("dev").unwrap();
        assert_eq!(dev.api_key, None);
        assert_eq!(dev.resolve_api_key().unwrap().as_deref(), Some(secret));
    }

    /// A plain (non-symlink) config keeps today's inline behaviour.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn add_inline_key_into_plain_config_stays_inline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let outcome = run_add(
            &path,
            "dev",
            api_key_entry("https://dev.example", "inline"),
            None,
        )
        .await
        .unwrap();
        assert_eq!(outcome.stored_key_file, None);
        let dev = load_catalog(&path).unwrap().remove("dev").unwrap();
        assert_eq!(dev.api_key.as_deref(), Some("inline"));
        assert_eq!(dev.api_key_file, None);
        assert!(!dir.path().join("keys").exists());
    }

    /// A stow-folded config directory (the directory itself is the symlink)
    /// would put `keys/` into the checkout: refused, nothing written.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn add_inline_key_into_folded_config_dir_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("dotfiles/agent-harbor");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(checkout.join("config.toml"), "").unwrap();
        let folded = dir.path().join("agent-harbor");
        std::os::unix::fs::symlink(&checkout, &folded).unwrap();
        let path = folded.join("config.toml");

        let err = run_add(
            &path,
            "dev",
            api_key_entry("https://dev.example", "s3cret"),
            None,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("--api-key-file"), "{err:#}");
        assert!(!checkout.join("keys").exists());
        assert_eq!(
            std::fs::read_to_string(checkout.join("config.toml")).unwrap(),
            ""
        );
    }

    /// `add`/`remove` on a plain existing config keep its mode unless an
    /// inline secret is written (then narrowed to 0600).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn catalog_writes_keep_mode_unless_inlining_a_secret() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let header = ServerEntry {
            url: "https://h.example".into(),
            auth_mode: ServerAuthMode::Header,
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
        };
        run_add(&path, "h", header, None).await.unwrap();
        assert_eq!(mode_of(&path), 0o644);
        run_remove(&path, "h", None).await.unwrap();
        assert_eq!(mode_of(&path), 0o644);
        run_add(&path, "k", api_key_entry("https://k.example", "x"), None)
            .await
            .unwrap();
        assert_eq!(mode_of(&path), 0o600);
    }
}

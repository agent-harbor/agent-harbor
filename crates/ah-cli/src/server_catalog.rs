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
//! mode.
//!
//! Secrets (`specs/Remote-Mode.md` RMODE-AREQ1): `add --api-key <key>` never
//! writes the key inline into the configuration. The user `config.toml` is a
//! configuration layer, readable inside the sandbox, and may be a dotfiles
//! checkout that gets committed; the key store beside it is hidden from
//! sandboxed workloads on every backend. So the key always goes to
//! `<config dir>/keys/<name>.apikey` (`0600`, directory `0700`) — next to the
//! *link*, not its target, when the config is a dotfiles-managed symlink — and
//! the entry records `api_key_file`. An inline `api_key` already in the user
//! configuration is migrated into that store the next time a command loads the
//! catalog ([`migrate_inline_api_keys`]).
//!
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
        /// OSS per-user API key (selects `auth_mode = "api_key"`). Stored in
        /// `<config dir>/keys/<name>.apikey` (mode 0600) and referenced as
        /// `api_key_file`; never written inline into the configuration.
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
        // `add` and `remove` load the catalog document to edit it, so they
        // migrate an inline key first (`list` does through
        // `load_user_catalog`). `status` reads the daemon, not the file, and
        // `proxy` resolves its server through `load_user_catalog`.
        if matches!(
            self.command,
            ServersCommand::Add { .. } | ServersCommand::Remove { .. }
        ) {
            migrate_inline_api_keys_reporting(&config_path);
        }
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
                    fallback_urls: Vec::new(),
                    url,
                    auth_mode,
                    api_key,
                    api_key_file: api_key_file.map(absolutize_key_file),
                    user_id: user,
                    enabled: !disabled,
                    ca_cert_file: None,
                };
                refuse_pinned_server_write(&config.provenance, &name, "add")?;
                let reload = daemon_reload_base_url(config);
                let outcome = run_add(&config_path, &name, entry, reload.as_deref()).await?;
                if let Some(key_file) = &outcome.stored_key_file {
                    println!(
                        "API key stored in {} (mode 0600) and referenced as api_key_file; \
                         it is not written into {}",
                        key_file.display(),
                        config_path.display()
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
    let Some(mut stream) = crate::session_broker::running_daemon_control_stream().await else {
        return Ok(None);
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
pub(crate) fn user_config_path(config: &ConfigResult) -> PathBuf {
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
pub(crate) fn daemon_reload_base_url(config: &ConfigResult) -> Option<String> {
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
    /// Set when an `--api-key` value was stored in the key store; the entry
    /// references it via `api_key_file`.
    pub stored_key_file: Option<PathBuf>,
}

/// Add or replace `[servers.<name>]`, then signal the daemon reload (best-effort).
///
/// An API key is never written inline (RMODE-AREQ1): one given as
/// [`ServerEntry::api_key`] is moved into `<config dir>/keys/<name>.apikey`
/// first ([`store_api_key_file`]) and the entry references it. A referenced
/// key file must already resolve to a key, so a typo surfaces here rather than
/// as a server that silently never authenticates.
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
    // What `keys/<name>.apikey` held before this add stored a key there, so a
    // configuration write that fails can put it back: the entry the file
    // still has may reference that file, and must not start presenting the
    // new key to its old URL.
    let mut replaced_key_file: Option<(PathBuf, Option<String>)> = None;
    match (entry.api_key.take(), entry.api_key_file.is_some()) {
        (Some(_), true) => {
            bail!("invalid server '{name}': give either an API key or an API key file, not both")
        }
        (Some(key), false) => {
            // `validate` refuses a blank key only for `auth_mode = "api_key"`.
            if key.trim().is_empty() {
                bail!("invalid server '{name}': the API key is empty");
            }
            let path = api_key_file_path(config_path, name)?;
            let previous = match std::fs::read_to_string(&path) {
                Ok(previous) => Some(previous),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("failed to read the key file '{}'", path.display())
                    });
                }
            };
            let key_file = store_api_key_file(config_path, name, &key)?;
            replaced_key_file = Some((key_file.clone(), previous));
            entry.api_key_file = Some(key_file.clone());
            outcome.stored_key_file = Some(key_file);
        }
        (None, true) => match entry
            .resolve_api_key()
            .map_err(|err| anyhow!("invalid server '{name}': {err}"))?
        {
            Some(_) => {}
            None => bail!("invalid server '{name}': the api key file is empty"),
        },
        (None, false) => {}
    }

    if let Err(err) = write_server_entry(config_path, name, &entry) {
        if let Some((key_file, previous)) = replaced_key_file {
            restore_key_file(&key_file, previous.as_deref());
        }
        return Err(err);
    }
    signal_reload_best_effort(reload_base_url).await;
    Ok(outcome)
}

/// Put `key_file` back as it was before [`run_add`] stored a key in it:
/// `previous` content, or no file. Best-effort, after a failed configuration
/// write whose error is the one reported; a failure here is logged without
/// key material.
fn restore_key_file(key_file: &Path, previous: Option<&str>) {
    let restored = match previous {
        Some(content) => config_core::writer::write_text_atomically_with(
            key_file,
            content,
            &config_core::writer::AtomicWriteOptions {
                new_file_mode: Some(0o600),
                private: true,
            },
        )
        .map_err(|err| format!("{err:#}")),
        None => std::fs::remove_file(key_file).map_err(|err| err.to_string()),
    };
    if let Err(err) = restored {
        tracing::warn!(
            key_file = %key_file.display(),
            error = %err,
            "could not restore the key file after a failed server add"
        );
    }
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

/// The key-store file `<dir of config_path>/keys/<name>.apikey` that holds
/// the API key of `[servers.<name>]`.
///
/// The directory is the *link's* (e.g. `~/.config/agent-harbor`), never the
/// resolved target's — the target lives in the dotfiles checkout the key must
/// stay out of. If the link's directory is itself a symlink (GNU stow folded
/// it into the checkout), `keys/` would land in the checkout too, so that case
/// is refused with a pointer to `--api-key-file`. A server name that is not a
/// plain file name is refused as well.
pub(crate) fn api_key_file_path(config_path: &Path, name: &str) -> Result<PathBuf> {
    let valid_name = !name.starts_with('.')
        && !name.is_empty()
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
    Ok(dir.join("keys").join(format!("{name}.apikey")))
}

/// Write `key` to [`api_key_file_path`] (`0600`, directory created `0700`) and
/// return the file's path. An existing file is replaced atomically.
///
/// On Windows the modes do not apply and no ACL is set: the file and
/// directory take the ACL they inherit from the user configuration directory,
/// as every other file this module writes there does.
pub(crate) fn store_api_key_file(config_path: &Path, name: &str, key: &str) -> Result<PathBuf> {
    let key_file = api_key_file_path(config_path, name)?;
    let keys_dir = key_file.parent().map(Path::to_path_buf).unwrap_or_default();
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

/// Store the CA certificate a hub pinned at first contact in
/// `<dir of config_path>/certs/<name>.crt` and return its path, which the
/// entry references as `ca_cert_file`. The directory rules are the key
/// store's ([`api_key_file_path`]): the link's directory, never a symlinked
/// one, and a server name that is a plain file name.
pub(crate) fn store_ca_cert_file(config_path: &Path, name: &str, pem: &str) -> Result<PathBuf> {
    // The key path validates the name and the directory; the certificate sits
    // beside `keys/`.
    let key_path = api_key_file_path(config_path, name)?;
    let config_dir = key_path
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let certs_dir = config_dir.join("certs");
    if !certs_dir.exists() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder
            .create(&certs_dir)
            .with_context(|| format!("failed to create '{}'", certs_dir.display()))?;
    }
    let cert_file = certs_dir.join(format!("{name}.crt"));
    config_core::writer::write_text_atomically_with(
        &cert_file,
        pem,
        &config_core::writer::AtomicWriteOptions {
            new_file_mode: Some(0o600),
            private: true,
        },
    )
    .with_context(|| {
        format!(
            "failed to store the CA certificate in '{}'",
            cert_file.display()
        )
    })?;
    Ok(cert_file)
}

/// What one [`migrate_inline_api_keys`] pass did. The notices name servers
/// and files, never key material.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InlineKeyMigration {
    /// Servers whose inline key was removed from the configuration, each with
    /// the key file its entry now references.
    pub migrated: Vec<(String, PathBuf)>,
    /// What to tell the user on stderr: one notice when keys were moved, and
    /// one warning per key that could not be (or whose configuration could
    /// not be rewritten), naming what to do about it.
    pub notices: Vec<String>,
}

/// The spellings of an inline key and of a key-file reference the catalog
/// accepts ([`ServerEntry`]'s aliases).
const INLINE_KEY_SPELLINGS: [&str; 2] = ["api_key", "api-key"];
const KEY_FILE_SPELLINGS: [&str; 2] = ["api_key_file", "api-key-file"];

/// One inline key a migration pass removes from the configuration.
struct PlannedKeyMove {
    name: String,
    /// The inline value, trimmed. The rewrite removes the inline key only
    /// while it still holds this value, so a concurrent edit is never lost.
    key: String,
    /// The key file that holds `key`.
    key_file: PathBuf,
    /// Whether the rewrite adds `api_key_file`; `false` when the entry
    /// already references a file holding the same key.
    add_reference: bool,
}

/// Move every inline `api_key` of the user configuration at `config_path`
/// into the key store beside it (RMODE-AREQ1; `specs/Remote-Mode.md`).
///
/// Run by the commands that load the user's server catalog
/// ([`load_user_catalog`], `ah servers add|remove`), before they read it. For
/// each `[servers.<name>]` entry with a non-empty inline key:
///
/// 1. the key is written to `keys/<name>.apikey` ([`store_api_key_file`]),
///    unless that file already holds it. A file holding a *different* key is
///    never overwritten: the entry is left as it is, with a warning;
/// 2. the configuration is rewritten through the compare-and-swap writer
///    (temp file, then rename; through a dotfiles symlink to its target),
///    replacing the inline key with `api_key_file`. An entry that already
///    references a file holding the same key only loses the inline copy; one
///    whose file holds another key is left alone, with a warning.
///
/// The key file is always written before the configuration, so an
/// interruption leaves the key in at least one place, and a second pass finds
/// the file already holding the key and only finishes the rewrite: the
/// migration is idempotent.
///
/// A configuration Agent Harbor may not write — a symlink into the Nix store,
/// a read-only file or directory — is not modified. The key file is still
/// written, and a warning tells the user to replace the inline key with the
/// reference in the file's source (their dotfiles). The same warning is given
/// on every pass until they do.
///
/// Failures never abort the command: an unreadable or unparsable file is left
/// for the catalog load to report, and every other failure is a warning.
pub fn migrate_inline_api_keys(config_path: &Path) -> InlineKeyMigration {
    let mut report = InlineKeyMigration::default();
    let Ok(content) = std::fs::read_to_string(config_path) else {
        return report;
    };
    // A parse error is the catalog load's to report (without source text).
    let Ok(document) = content.parse::<Document>() else {
        return report;
    };
    let Some(servers) = document.get("servers").and_then(Item::as_table_like) else {
        return report;
    };
    let config = config_path.display();
    let mut planned = Vec::new();
    for (name, item) in servers.iter() {
        let Some(entry) = item.as_table_like() else {
            continue;
        };
        let Some(key) = INLINE_KEY_SPELLINGS
            .iter()
            .find_map(|spelling| entry.get(spelling).and_then(Item::as_str))
            .map(str::trim)
            .filter(|key| !key.is_empty())
        else {
            continue;
        };
        if let Some(reference) = KEY_FILE_SPELLINGS
            .iter()
            .find_map(|spelling| entry.get(spelling).and_then(Item::as_str))
        {
            let reference = PathBuf::from(reference);
            if read_key_file(&reference).ok().flatten().as_deref() == Some(key) {
                planned.push(PlannedKeyMove {
                    name: name.to_string(),
                    key: key.to_string(),
                    key_file: reference,
                    add_reference: false,
                });
            } else {
                report.notices.push(format!(
                    "warning: [servers.{name}] in {config} sets both api_key_file and an inline \
                     api_key that is not the key in that file, so it was left as it is; remove \
                     the inline api_key (sandboxed agents can read it)"
                ));
            }
            continue;
        }
        let key_file = match api_key_file_path(config_path, name) {
            Ok(path) => path,
            Err(err) => {
                report.notices.push(format!(
                    "warning: the inline API key of [servers.{name}] in {config} (readable by \
                     sandboxed agents) could not be moved into the key store: {err:#}"
                ));
                continue;
            }
        };
        match read_key_file(&key_file) {
            Ok(Some(stored)) if stored == key => {}
            Ok(Some(_)) => {
                report.notices.push(format!(
                    "warning: [servers.{name}] in {config} holds an inline API key (readable by \
                     sandboxed agents), and {} already holds a different key, so neither was \
                     changed; decide which key is current, put it in that file, and replace the \
                     inline api_key with api_key_file = \"{}\"",
                    key_file.display(),
                    key_file.display()
                ));
                continue;
            }
            Ok(None) => {
                if let Err(err) = store_api_key_file(config_path, name, key) {
                    report.notices.push(format!(
                        "warning: the inline API key of [servers.{name}] in {config} (readable \
                         by sandboxed agents) could not be moved into the key store: {err:#}"
                    ));
                    continue;
                }
            }
            Err(err) => {
                report.notices.push(format!(
                    "warning: the inline API key of [servers.{name}] in {config} (readable by \
                     sandboxed agents) was not moved, because {} cannot be read: {err}",
                    key_file.display()
                ));
                continue;
            }
        }
        planned.push(PlannedKeyMove {
            name: name.to_string(),
            key: key.to_string(),
            key_file,
            add_reference: true,
        });
    }
    if planned.is_empty() {
        return report;
    }

    if let Some(reason) = unwritable_config_reason(config_path) {
        for step in &planned {
            report.notices.push(format!(
                "warning: {config} holds the API key of [servers.{}] inline, where sandboxed \
                 agents can read it, and Agent Harbor does not rewrite it ({reason}). The key is \
                 stored in {}: in the source of that file (your dotfiles or Home Manager \
                 configuration), replace the api_key line with api_key_file = \"{}\"",
                step.name,
                step.key_file.display(),
                step.key_file.display()
            ));
        }
        return report;
    }

    let edit = |doc: &mut Document| -> Result<()> {
        let Some(servers) = doc.get_mut("servers").and_then(Item::as_table_like_mut) else {
            return Ok(());
        };
        for step in &planned {
            let Some(entry) = servers.get_mut(&step.name).and_then(Item::as_table_like_mut) else {
                continue;
            };
            let mut removed = false;
            for spelling in INLINE_KEY_SPELLINGS {
                // Only the value this pass stored: a key edited in between is
                // kept, and found by the next pass.
                if entry.get(spelling).and_then(Item::as_str).map(str::trim)
                    == Some(step.key.as_str())
                {
                    entry.remove(spelling);
                    removed = true;
                }
            }
            let has_reference =
                KEY_FILE_SPELLINGS.iter().any(|spelling| entry.contains_key(spelling));
            if removed && step.add_reference && !has_reference {
                entry.insert(
                    "api_key_file",
                    value(step.key_file.to_string_lossy().as_ref()),
                );
            }
        }
        Ok(())
    };
    if let Err(err) = write_catalog_document(config_path, &edit) {
        for step in &planned {
            report.notices.push(format!(
                "warning: {config} holds the API key of [servers.{}] inline, where sandboxed \
                 agents can read it, and could not be rewritten: {err:#}. The key is stored in \
                 {}: replace the api_key line with api_key_file = \"{}\"",
                step.name,
                step.key_file.display(),
                step.key_file.display()
            ));
        }
        return report;
    }

    report.migrated =
        planned.iter().map(|step| (step.name.clone(), step.key_file.clone())).collect();
    let names = planned
        .iter()
        .map(|step| format!("[servers.{}]", step.name))
        .collect::<Vec<_>>()
        .join(", ");
    let mut notice = format!(
        "moved the inline API key of {names} out of {config}, where sandboxed agents can read \
         it, into the key store (keys/<name>.apikey, mode 0600); the entry now references it \
         as api_key_file"
    );
    if config_core::writer::is_managed_path(config_path) {
        notice.push_str(
            "; the file is dotfiles-managed, so the key may remain in its history: rotate it if \
             that history was ever shared",
        );
    }
    report.notices.push(notice);
    report
}

/// [`migrate_inline_api_keys`], printing its notices on stderr.
pub fn migrate_inline_api_keys_reporting(config_path: &Path) -> InlineKeyMigration {
    let report = migrate_inline_api_keys(config_path);
    for notice in &report.notices {
        eprintln!("ah: {notice}");
    }
    report
}

/// The key a key file holds, trimmed: `None` when the file does not exist or
/// is empty. Read with [`ServerEntry::resolve_api_key`]'s semantics (`~`
/// expanded), so the comparison is with what the daemon would send.
fn read_key_file(path: &Path) -> Result<Option<String>, String> {
    if !path.starts_with("~") && !path.exists() && path.symlink_metadata().is_err() {
        return Ok(None);
    }
    ServerEntry {
        url: String::new(),
        fallback_urls: Vec::new(),
        auth_mode: ServerAuthMode::ApiKey,
        api_key: None,
        api_key_file: Some(path.to_path_buf()),
        user_id: None,
        enabled: true,
        ca_cert_file: None,
    }
    .resolve_api_key()
}

/// Why Agent Harbor may not rewrite the configuration at `config_path`, or
/// `None` when it may. The shared writer refuses a symlink into the Nix store
/// or onto a read-only file itself; a plain read-only file it would replace
/// (the rename needs only the directory), so that is checked here, as is a
/// read-only directory.
fn unwritable_config_reason(config_path: &Path) -> Option<String> {
    let target = match config_core::writer::resolve_write_target(config_path) {
        Ok(target) => target,
        Err(err) => return Some(format!("{err:#}")),
    };
    let resolved = &target.resolved;
    if resolved.starts_with("/nix/store") {
        return Some(format!(
            "it is a link into the read-only Nix store, {}",
            resolved.display()
        ));
    }
    let readonly = |path: &Path| {
        std::fs::metadata(path)
            .map(|meta| meta.permissions().readonly())
            .unwrap_or(true)
    };
    if readonly(resolved) {
        return Some(if target.via_symlink {
            format!("it is a link to the read-only file {}", resolved.display())
        } else {
            "the file is read-only".to_string()
        });
    }
    if let Some(dir) = resolved.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        if readonly(dir) {
            return Some(format!("its directory {} is read-only", dir.display()));
        }
    }
    None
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
    let catalog = parse_servers_catalog(&content).map_err(|err| anyhow!(err))?;
    // Every later REST client for a server that pinned its own CA
    // (`ca_cert_file`, written by `ah login --bootstrap-token`) must trust
    // it; the catalog is where the CLI learns that.
    trust_catalog_cas(&catalog);
    Ok(catalog)
}

/// Register each entry's `ca_cert_file` with the REST client's per-server
/// trust registry ([`ah_rest_client::trust`]).
pub(crate) fn trust_catalog_cas(catalog: &std::collections::BTreeMap<String, ServerEntry>) {
    for entry in catalog.values() {
        ah_rest_client::trust::sync_catalog_entry(
            &entry.addresses().collect::<Vec<_>>(),
            entry.resolved_ca_cert_file().as_deref(),
        );
    }
}

/// How a read of the user's server catalog treats an inline `api_key` it
/// finds (RMODE-AREQ1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CatalogRead {
    /// Move it into the key store before reading ([`migrate_inline_api_keys`]),
    /// with the notice on stderr: what a user-facing `ah` command does.
    #[default]
    MigrateInlineKeys,
    /// Read the file as it is. The daemon reads the catalog this way: it never
    /// writes the user configuration, and its stderr is a log nobody reads at
    /// the moment a warning would need acting on.
    ReadOnly,
}

/// Load the user's server catalog from `config_path`, falling back to the XDG
/// user config path (`~/.config/agent-harbor/config.toml`) when `config_path`
/// is the platform default and does not exist on disk (e.g. macOS with a
/// dotfiles-stowed `~/.config/agent-harbor/config.toml`).
///
/// An inline `api_key` in that file is migrated into the key store first
/// ([`migrate_inline_api_keys`]), with its notice on stderr; the daemon reads
/// with [`load_user_catalog_with`] and [`CatalogRead::ReadOnly`] instead.
pub fn load_user_catalog(
    config_path: &Path,
) -> Result<std::collections::BTreeMap<String, ServerEntry>> {
    load_user_catalog_with(config_path, CatalogRead::MigrateInlineKeys)
}

/// [`load_user_catalog`], migrating an inline key first only when `read` says
/// so.
pub fn load_user_catalog_with(
    config_path: &Path,
    read: CatalogRead,
) -> Result<std::collections::BTreeMap<String, ServerEntry>> {
    let path = if config_path.exists() {
        config_path.to_path_buf()
    } else if config_path == config_core::paths::platform_user_config_path()
        && config_core::paths::xdg_user_config_path().exists()
    {
        config_core::paths::xdg_user_config_path()
    } else {
        return Ok(Default::default());
    };
    if read == CatalogRead::MigrateInlineKeys {
        migrate_inline_api_keys_reporting(&path);
    }
    load_catalog(&path)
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
        // No `api_key`: a key is never written inline (RMODE-AREQ1); `run_add`
        // has moved it into the key store and set `api_key_file`.
        if let Some(api_key_file) = &entry.api_key_file {
            table["api_key_file"] = value(api_key_file.to_string_lossy().as_ref());
        }
        if let Some(ca_cert_file) = &entry.ca_cert_file {
            table["ca_cert_file"] = value(ca_cert_file.to_string_lossy().as_ref());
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
    write_catalog_document(path, &edit)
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
    write_catalog_document(path, &edit)
}

/// Commit `edit` of the catalog document through the shared compare-and-swap
/// config writer. A parse error names the file and offset only: a TOML error
/// renders source text, which can hold an inline `api_key`.
///
/// A new file is created `0600`. An existing file keeps its mode — a config
/// tracked in a dotfiles checkout must not have its permissions churned. No
/// writer here puts key material into the file (RMODE-AREQ1), so it is never
/// narrowed either.
fn write_catalog_document(path: &Path, edit: &dyn Fn(&mut Document) -> Result<()>) -> Result<()> {
    config_core::writer::edit_config_cas(
        path,
        edit,
        &config_core::writer::CasOptions {
            atomic: config_core::writer::AtomicWriteOptions {
                new_file_mode: Some(0o600),
                private: false,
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
                address_index: 0,
                connects: 0,
                last_failure: None,
                last_error: error.map(str::to_string),
                stopped_uploads: 0,
                open_streams: Default::default(),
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
            address_index: 0,
            connects: 1,
            last_failure: None,
            last_error: None,
            stopped_uploads: 0,
            open_streams: Default::default(),
        };
        let running = server_connections_json(Some(std::slice::from_ref(&row)));
        assert_eq!(running["daemon"], "running");
        assert_eq!(running["servers"][0]["name"], "hub");
        assert_eq!(running["servers"][0]["state"], "online");
        // FHA-M5: the count of stopped uploads is always present, 0 when none.
        assert_eq!(running["servers"][0]["stopped_uploads"], 0);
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
            fallback_urls: Vec::new(),
            url: url.to_string(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some(key.to_string()),
            api_key_file: None,
            user_id: Some("alice".to_string()),
            enabled: true,
            ca_cert_file: None,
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

    /// `ah servers add` writes `[servers.<name>]` with the key in the key
    /// store (`0600`) and none in the config, keeps the config's mode,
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
        assert_eq!(dev.api_key, None, "RMODE-AREQ1: never inline");
        assert_eq!(dev.resolve_api_key().unwrap().as_deref(), Some("secret"));
        assert!(!content.contains("secret"), "{content}");
        assert!(dev.enabled);
        // Pre-existing comment + unrelated key survived (toml_edit preservation).
        assert!(
            content.contains("# my agent-harbor config"),
            "existing comment must be preserved, got:\n{content}"
        );
        assert!(content.contains("ui = \"tui\""));
        // The key file is owner-only; the config holds no secret and keeps
        // the mode it had.
        #[cfg(unix)]
        {
            assert_eq!(mode_of(&dir.path().join("keys").join("dev.apikey")), 0o600);
            assert_eq!(mode_of(&dir.path().join("keys")), 0o700);
        }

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
                fallback_urls: Vec::new(),
                url: "http://192.168.1.100:4000".to_string(),
                auth_mode: ServerAuthMode::Header,
                api_key: None,
                api_key_file: None,
                user_id: Some("alice".to_string()),
                enabled: true,
                ca_cert_file: None,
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
            fallback_urls: Vec::new(),
            url: url.to_string(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: None,
            api_key_file: Some(key_file.to_path_buf()),
            user_id: None,
            enabled: true,
            ca_cert_file: None,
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

    /// RMODE-AREQ1: a plain (non-symlink) config gets no inline key either:
    /// the key goes to `<config dir>/keys/<name>.apikey` (0600, dir 0700).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn add_inline_key_into_plain_config_stores_a_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let outcome = run_add(
            &path,
            "dev",
            api_key_entry("https://dev.example", "inline-secret"),
            None,
        )
        .await
        .unwrap();
        let key_file = dir.path().join("keys").join("dev.apikey");
        assert_eq!(outcome.stored_key_file.as_deref(), Some(key_file.as_path()));
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(!content.contains("inline-secret"), "{content}");
        let dev = load_catalog(&path).unwrap().remove("dev").unwrap();
        assert_eq!(dev.api_key, None);
        assert_eq!(dev.api_key_file.as_deref(), Some(key_file.as_path()));
        assert_eq!(
            dev.resolve_api_key().unwrap().as_deref(),
            Some("inline-secret")
        );
        assert_eq!(
            std::fs::read_to_string(&key_file).unwrap(),
            "inline-secret\n"
        );
        #[cfg(unix)]
        {
            assert_eq!(mode_of(&key_file), 0o600);
            assert_eq!(mode_of(&dir.path().join("keys")), 0o700);
        }
    }

    /// Both a key and a key file is a caller error, not a silent preference.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn add_with_both_a_key_and_a_key_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let key_file = dir.path().join("dev.key");
        std::fs::write(&key_file, "file-secret\n").unwrap();
        let mut entry = api_key_entry("https://dev.example", "inline-secret");
        entry.api_key_file = Some(key_file);
        assert!(run_add(&path, "dev", entry, None).await.is_err());
        assert!(!path.exists());
        assert!(!dir.path().join("keys").exists());
    }

    /// A server name that is not a plain file name never reaches the file
    /// system: `../x` cannot put a key file outside `keys/`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn add_inline_key_under_a_path_like_name_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let path = config_dir.join("config.toml");
        for name in ["../x", "a/b", "..", ".hidden", "a\\b"] {
            let entry = api_key_entry("https://dev.example", "inline-secret");
            let err = run_add(&path, name, entry, None).await.expect_err(name);
            assert!(!format!("{err:#}").contains("inline-secret"), "{err:#}");
        }
        assert!(!path.exists());
        assert!(!config_dir.join("keys").exists());
        assert!(!dir.path().join("x.apikey").exists());
        assert!(!dir.path().join("keys").exists());
    }

    /// An add whose configuration write fails (here: a link to a read-only
    /// file, which the shared writer refuses) puts `keys/<name>.apikey` back
    /// as it was, so the entry the file still has never presents the new key
    /// to its old URL; with no file before, none is left behind.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_failed_add_restores_the_key_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        std::fs::create_dir_all(&store).unwrap();
        let target = store.join("config.toml");
        std::fs::write(&target, "").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).unwrap();
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let link = config_dir.join("config.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let fresh = run_add(
            &link,
            "new",
            api_key_entry("https://new.example", "sk-new"),
            None,
        );
        assert!(fresh.await.is_err());
        assert!(!config_dir.join("keys/new.apikey").exists());

        let old = store_api_key_file(&link, "dev", "sk-old").unwrap();
        let replace = run_add(
            &link,
            "dev",
            api_key_entry("https://dev.example", "sk-new"),
            None,
        );
        assert!(replace.await.is_err());
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "sk-old\n");
        assert_eq!(mode_of(&old), 0o600);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "");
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

    /// `add`/`remove` on a plain existing config keep its mode, including an
    /// add with an API key: the key goes to the key store, not the config.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn catalog_writes_keep_the_config_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let header = ServerEntry {
            fallback_urls: Vec::new(),
            url: "https://h.example".into(),
            auth_mode: ServerAuthMode::Header,
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        };
        run_add(&path, "h", header, None).await.unwrap();
        assert_eq!(mode_of(&path), 0o644);
        run_remove(&path, "h", None).await.unwrap();
        assert_eq!(mode_of(&path), 0o644);
        run_add(&path, "k", api_key_entry("https://k.example", "x"), None)
            .await
            .unwrap();
        assert_eq!(mode_of(&path), 0o644);
        assert_eq!(mode_of(&dir.path().join("keys").join("k.apikey")), 0o600);
    }

    // ── RMODE-AREQ1: migrating inline keys into the key store ──────────────

    const INLINE_CATALOG: &str = "# my servers\n[servers.dev]\nurl = \"https://dev.example\"\n\
         auth_mode = \"api_key\"\napi_key = \"sk-inline-dev\" # old\nenabled = true\n\n\
         [servers.peer]\nurl = \"https://peer.example\"\nauth-mode = \"api_key\"\n\
         api-key = \"sk-inline-peer\"\n\n[servers.open]\nurl = \"https://open.example\"\n\
         auth_mode = \"header\"\n";

    fn assert_resolves(path: &Path, name: &str, key: &str) {
        let entry = load_catalog(path).unwrap().remove(name).unwrap();
        assert_eq!(entry.resolve_api_key().unwrap().as_deref(), Some(key));
    }

    /// A plain config: both spellings of an inline key move into
    /// `keys/<name>.apikey` (0600, dir 0700), the entries reference them, the
    /// rest of the file (comments, other entries) is kept, one notice is
    /// given, and the keys resolve as before. A second pass changes nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn migration_moves_inline_keys_of_a_plain_config_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, INLINE_CATALOG).unwrap();

        let report = migrate_inline_api_keys(&path);
        let keys = dir.path().join("keys");
        assert_eq!(
            report.migrated,
            vec![
                ("dev".to_string(), keys.join("dev.apikey")),
                ("peer".to_string(), keys.join("peer.apikey"))
            ]
        );
        assert_eq!(report.notices.len(), 1, "{:?}", report.notices);
        assert!(report.notices[0].contains("[servers.dev], [servers.peer]"));
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(!content.contains("sk-inline"), "{content}");
        assert!(content.contains("# my servers") && content.contains("[servers.open]"));
        assert!(!report.notices.iter().any(|notice| notice.contains("sk-inline")));
        assert_resolves(&path, "dev", "sk-inline-dev");
        assert_resolves(&path, "peer", "sk-inline-peer");
        assert_eq!(
            std::fs::read_to_string(keys.join("dev.apikey")).unwrap(),
            "sk-inline-dev\n"
        );
        #[cfg(unix)]
        {
            assert_eq!(mode_of(&keys.join("dev.apikey")), 0o600);
            assert_eq!(mode_of(&keys.join("peer.apikey")), 0o600);
            assert_eq!(mode_of(&keys), 0o700);
        }

        let again = migrate_inline_api_keys(&path);
        assert_eq!(again, InlineKeyMigration::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    }

    /// An interrupted migration (key file written, config not yet rewritten)
    /// is finished by the next pass, which reuses the file holding the key.
    #[test]
    #[serial_test::parallel(env)]
    fn migration_finishes_an_interrupted_pass() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, INLINE_CATALOG).unwrap();
        store_api_key_file(&path, "dev", "sk-inline-dev").unwrap();

        let report = migrate_inline_api_keys(&path);
        assert_eq!(report.migrated.len(), 2, "{report:?}");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-inline"));
        assert_resolves(&path, "dev", "sk-inline-dev");
    }

    /// A key file that already holds a different key is never overwritten:
    /// that entry keeps its inline key, with a warning that names the file and
    /// no key; the other entries migrate.
    #[test]
    #[serial_test::parallel(env)]
    fn migration_leaves_a_colliding_key_file_and_its_entry_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, INLINE_CATALOG).unwrap();
        let other = store_api_key_file(&path, "dev", "sk-other-dev").unwrap();

        let report = migrate_inline_api_keys(&path);
        assert_eq!(
            report.migrated,
            vec![("peer".to_string(), dir.path().join("keys/peer.apikey"))]
        );
        let warning = report
            .notices
            .iter()
            .find(|notice| notice.contains("[servers.dev]"))
            .expect("a collision warning");
        assert!(warning.starts_with("warning:") && warning.contains("dev.apikey"));
        assert!(!report.notices.iter().any(|notice| notice.contains("sk-")));
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "sk-other-dev\n");
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("api_key = \"sk-inline-dev\""), "{content}");
        assert!(!content.contains("sk-inline-peer"), "{content}");
        assert_resolves(&path, "dev", "sk-inline-dev");
    }

    /// An entry that already references a key file holding the same key only
    /// loses its inline copy; one whose file holds another key is left alone.
    #[test]
    #[serial_test::parallel(env)]
    fn migration_drops_a_redundant_inline_copy_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let same = dir.path().join("same.key");
        let differ = dir.path().join("differ.key");
        std::fs::write(&same, "sk-same\n").unwrap();
        std::fs::write(&differ, "sk-file\n").unwrap();
        std::fs::write(
            &path,
            format!(
                "[servers.a]\nurl = \"https://a.example\"\nauth_mode = \"api_key\"\n\
                 api_key = \"sk-same\"\napi_key_file = \"{}\"\n\n\
                 [servers.b]\nurl = \"https://b.example\"\nauth_mode = \"api_key\"\n\
                 api_key = \"sk-inline-b\"\napi_key_file = \"{}\"\n",
                same.display(),
                differ.display()
            ),
        )
        .unwrap();

        let report = migrate_inline_api_keys(&path);
        assert_eq!(report.migrated, vec![("a".to_string(), same.clone())]);
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(!content.contains("sk-same"), "{content}");
        assert!(content.contains("sk-inline-b"), "{content}");
        assert!(!dir.path().join("keys").exists());
        assert_resolves(&path, "a", "sk-same");
        assert!(report.notices.iter().any(|n| n.contains("[servers.b]")));
    }

    /// A config Agent Harbor may not write — a read-only plain file, or a
    /// link to a read-only target (as Home Manager's into the Nix store) —
    /// is not modified: the key file is written, and a warning says what to
    /// change in the file's source. The warning repeats on the next pass.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn migration_never_modifies_a_read_only_config() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();

        let plain_dir = dir.path().join("plain");
        std::fs::create_dir_all(&plain_dir).unwrap();
        let plain = plain_dir.join("config.toml");
        std::fs::write(&plain, INLINE_CATALOG).unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o444)).unwrap();

        let store = dir.path().join("store");
        std::fs::create_dir_all(&store).unwrap();
        let target = store.join("config.toml");
        std::fs::write(&target, INLINE_CATALOG).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).unwrap();
        let linked_dir = dir.path().join("linked");
        std::fs::create_dir_all(&linked_dir).unwrap();
        let link = linked_dir.join("config.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        for (config, config_dir, file) in
            [(&plain, &plain_dir, &plain), (&link, &linked_dir, &target)]
        {
            for _pass in 0..2 {
                let report = migrate_inline_api_keys(config);
                assert!(report.migrated.is_empty(), "{report:?}");
                assert_eq!(report.notices.len(), 2, "{:?}", report.notices);
                for notice in &report.notices {
                    assert!(notice.starts_with("warning:"), "{notice}");
                    assert!(notice.contains("api_key_file = "), "{notice}");
                    assert!(!notice.contains("sk-inline"), "{notice}");
                }
                assert_eq!(std::fs::read_to_string(file).unwrap(), INLINE_CATALOG);
                assert_eq!(mode_of(file), 0o444);
                let keys = config_dir.join("keys");
                assert_eq!(
                    std::fs::read_to_string(keys.join("dev.apikey")).unwrap(),
                    "sk-inline-dev\n"
                );
                assert_eq!(mode_of(&keys.join("dev.apikey")), 0o600);
            }
        }
        assert!(is_symlink(&link));
        assert!(!store.join("keys").exists(), "keys never beside the target");
    }

    /// A dotfiles symlink into a writable checkout is rewritten through the
    /// link (its target changes, the link stays), with the key stored beside
    /// the link, and the notice says the key may remain in the history.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn migration_rewrites_a_writable_dotfiles_link_through() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();
        let source = dotfiles.join("config.toml");
        std::fs::write(&source, INLINE_CATALOG).unwrap();
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let link = config_dir.join("config.toml");
        std::os::unix::fs::symlink(&source, &link).unwrap();

        let report = migrate_inline_api_keys(&link);
        assert_eq!(report.migrated.len(), 2, "{report:?}");
        assert!(
            report.notices[0].contains("history"),
            "{:?}",
            report.notices
        );
        assert!(is_symlink(&link));
        assert!(!std::fs::read_to_string(&source).unwrap().contains("sk-inline"));
        assert!(config_dir.join("keys/dev.apikey").exists());
        assert!(!dotfiles.join("keys").exists());
        assert_resolves(&link, "dev", "sk-inline-dev");
    }

    /// The daemon's read ([`CatalogRead::ReadOnly`]) returns the inline key as
    /// it is and writes nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn a_read_only_catalog_read_never_migrates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, INLINE_CATALOG).unwrap();
        let catalog = load_user_catalog_with(&path, CatalogRead::ReadOnly).unwrap();
        assert_eq!(catalog["dev"].api_key.as_deref(), Some("sk-inline-dev"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), INLINE_CATALOG);
        assert!(!dir.path().join("keys").exists());
    }

    /// `load_user_catalog` migrates before it reads, and returns the entries
    /// resolving to the same keys.
    #[test]
    #[serial_test::parallel(env)]
    fn loading_the_user_catalog_migrates_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, INLINE_CATALOG).unwrap();
        let catalog = load_user_catalog(&path).unwrap();
        assert_eq!(catalog["dev"].api_key, None);
        assert_eq!(
            catalog["dev"].resolve_api_key().unwrap().as_deref(),
            Some("sk-inline-dev")
        );
        assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-inline"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_pinned_ca_is_stored_beside_the_keys_and_the_entry_references_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let pem = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        let stored = store_ca_cert_file(&config, "10.0.0.5-8443", pem).unwrap();
        assert_eq!(stored, dir.path().join("certs/10.0.0.5-8443.crt"));
        assert_eq!(std::fs::read_to_string(&stored).unwrap(), pem);
        #[cfg(unix)]
        {
            assert_eq!(mode_of(&stored), 0o600);
            assert_eq!(mode_of(&dir.path().join("certs")), 0o700);
        }
        // A server name that is not a plain file name never reaches the path.
        assert!(store_ca_cert_file(&config, "../escape", pem).is_err());
        assert!(!dir.path().join("escape.crt").exists());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn ca_cert_file_survives_the_catalog_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let mut entry = api_key_entry("https://10.0.0.5:8443", "sk-hub");
        entry.ca_cert_file = Some(dir.path().join("certs/hub.crt"));
        run_add(&config, "hub", entry, None).await.unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(text.contains("ca_cert_file"), "{text}");
        let loaded = load_catalog(&config).unwrap();
        assert_eq!(
            loaded["hub"].ca_cert_file.as_deref(),
            Some(dir.path().join("certs/hub.crt").as_path())
        );
        // An entry without one writes no key.
        run_add(
            &config,
            "plain",
            api_key_entry("https://h.example", "sk-plain"),
            None,
        )
        .await
        .unwrap();
        let plain = std::fs::read_to_string(&config).unwrap();
        assert_eq!(plain.matches("ca_cert_file").count(), 1, "{plain}");
    }
}

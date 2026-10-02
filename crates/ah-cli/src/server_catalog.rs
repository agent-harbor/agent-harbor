// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

//! `ah servers add|list|remove` — the connected-servers catalog CLI
//! (Remote-Mode M3).
//!
//! These commands manage the `[servers.<name>]` section of the workstation's
//! user config (`~/.config/agent-harbor/config.toml`). The local resident
//! daemon reads every enabled entry and maintains an authenticated control
//! connection to it (`specs/Remote-Mode.md` §3).
//!
//! Mutations (`add` / `remove`) are written **atomically** — the new document is
//! staged in a sibling temp file, `fsync`ed, then `rename`d over the target — so
//! a crash or a concurrent reader never observes a truncated/torn config. The
//! file is written `0600` because an `api_key` entry is secret credential
//! material. After a successful mutation the running local daemon is signalled
//! via `POST /api/v1/config/reload` with `subsystem: "servers"` so it re-reads
//! the catalog without a restart.

use std::io::Write as _;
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
        /// OSS per-user API key (selects `auth_mode = "api_key"`).
        #[arg(long = "api-key")]
        api_key: Option<String>,
        /// Cooperative user identity, sent as `X-User-Id` for attribution.
        #[arg(long = "user")]
        user: Option<String>,
        /// Explicit auth mode (`api_key`, `header`, or `oauth2`). Inferred from
        /// the presence of `--api-key` when omitted.
        #[arg(long = "auth-mode")]
        auth_mode: Option<String>,
        /// Register the server but leave it disabled (daemon will not connect).
        #[arg(long = "disabled")]
        disabled: bool,
    },
    /// List every configured server as a table (name, URL, auth mode, enabled).
    List,
    /// Remove `[servers.<name>]` from the catalog.
    Remove {
        /// Short name of the server to drop.
        name: String,
    },
}

impl ServersArgs {
    pub async fn run(self, config: &ConfigResult, json: bool) -> Result<()> {
        let config_path = user_config_path(config);
        match self.command {
            ServersCommand::Add {
                name,
                url,
                api_key,
                user,
                auth_mode,
                disabled,
            } => {
                let auth_mode = resolve_auth_mode(auth_mode.as_deref(), api_key.is_some())?;
                let entry = ServerEntry {
                    url,
                    auth_mode,
                    api_key,
                    user_id: user,
                    enabled: !disabled,
                };
                let reload = daemon_reload_base_url(config);
                run_add(&config_path, &name, entry, reload.as_deref()).await?;
                println!("Added server '{name}' to {}", config_path.display());
                Ok(())
            }
            ServersCommand::List => {
                let servers = load_catalog(&config_path)?;
                if json {
                    crate::rest_cli::print_json(&servers_list_json(&servers))?;
                } else {
                    print!("{}", format_servers_table(&servers));
                }
                Ok(())
            }
            ServersCommand::Remove { name } => {
                let reload = daemon_reload_base_url(config);
                run_remove(&config_path, &name, reload.as_deref()).await?;
                println!("Removed server '{name}' from {}", config_path.display());
                Ok(())
            }
        }
    }
}

/// The user-scope config file the catalog is written to.
fn user_config_path(config: &ConfigResult) -> PathBuf {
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

/// Add or replace `[servers.<name>]`, then signal the daemon reload (best-effort).
pub async fn run_add(
    config_path: &Path,
    name: &str,
    entry: ServerEntry,
    reload_base_url: Option<&str>,
) -> Result<()> {
    if name.trim().is_empty() {
        bail!("server name must not be empty");
    }
    entry.validate().map_err(|err| anyhow!("invalid server '{name}': {err}"))?;
    // Stricter URL check than the schema-level prefix test: reject anything the
    // daemon could not actually dial.
    url::Url::parse(entry.url.trim())
        .map_err(|err| anyhow!("invalid server url '{}': {err}", entry.url))?;

    write_server_entry(config_path, name, &entry)?;
    signal_reload_best_effort(reload_base_url).await;
    Ok(())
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
/// every other key, comment, and formatting. Writes atomically at `0600`.
fn write_server_entry(path: &Path, name: &str, entry: &ServerEntry) -> Result<()> {
    let mut doc = read_document(path)?;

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
    if let Some(user_id) = &entry.user_id {
        table["user_id"] = value(user_id.as_str());
    }
    table["enabled"] = value(entry.enabled);
    servers.insert(name, Item::Table(table));

    write_document_atomic_0600(path, &doc.to_string())
}

/// Remove `[servers.<name>]` from the document at `path`, atomically.
fn remove_server_entry(path: &Path, name: &str) -> Result<()> {
    if !path.exists() {
        bail!("configuration file '{}' does not exist", path.display());
    }
    let mut doc = read_document(path)?;
    let removed = doc
        .get_mut("servers")
        .and_then(Item::as_table_mut)
        .and_then(|servers| servers.remove(name))
        .is_some();
    if !removed {
        bail!("server '{name}' is not configured in {}", path.display());
    }
    write_document_atomic_0600(path, &doc.to_string())
}

fn read_document(path: &Path) -> Result<Document> {
    if !path.exists() {
        return Ok(Document::new());
    }
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read config '{}'", path.display()))?;
    if content.trim().is_empty() {
        return Ok(Document::new());
    }
    content.parse::<Document>().map_err(|err| {
        // A TOML error owns source text, so keeping it as an anyhow cause leaks
        // credentials through both normal and Debug error-chain formatting.
        let location =
            err.span().map(|span| format!(" at byte {}", span.start)).unwrap_or_default();
        anyhow!(
            "failed to parse config '{}'{location}: invalid TOML",
            path.display()
        )
    })
}

/// Write `contents` to `path` atomically (temp file in the same directory,
/// `fsync`, then `rename`) with `0600` permissions.
///
/// The temp+rename is what makes the write atomic: a reader either sees the old
/// complete file or the new complete file, never a half-written one, and an
/// interrupted run cannot truncate the config. `0600` because a server entry may
/// carry a secret `api_key`.
fn write_document_atomic_0600(path: &Path, contents: &str) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&parent)
        .with_context(|| format!("failed to create config directory '{}'", parent.display()))?;

    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("config.toml");
    let temp = parent.join(format!(".{file_name}.{}.tmp", std::process::id()));

    let write_result = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&temp)?;
        file.write_all(contents.as_bytes())?;
        // fsync the file so the bytes are durable before the rename publishes it.
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(anyhow!(
            "failed to write config '{}': {err}",
            temp.display()
        ));
    }

    // On some platforms create+truncate can widen an existing temp's mode; pin
    // it to 0600 explicitly before publishing.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(err) = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(&temp);
            return Err(anyhow!(
                "failed to set 0600 on config '{}': {err}",
                temp.display()
            ));
        }
    }

    std::fs::rename(&temp, path).map_err(|err| {
        let _ = std::fs::remove_file(&temp);
        anyhow!("failed to replace config '{}': {err}", path.display())
    })?;

    // Best-effort directory fsync so the rename itself is durable.
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(&parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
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
                entry.get("api_key").is_none(),
                "listing must contain metadata only"
            );
            assert_eq!(entry["url"], "https://harbor.example");
            assert_eq!(entry["auth_mode"], "api_key");
            assert_eq!(entry["user_id"], "alice");
            assert_eq!(entry["enabled"], true);
        }
    }

    #[test]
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
            user_id: Some("alice".to_string()),
            enabled: true,
        }
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// `ah servers add` writes `[servers.<name>]` with `0600` permissions,
    /// preserves an existing comment, and — the atomicity guarantee — never
    /// exposes a torn/partial file even under a concurrent reader hammering the
    /// path across many rewrites.
    #[tokio::test]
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
}

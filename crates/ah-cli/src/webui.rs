// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah webui` subcommand
//!
//! Starts the REST API server with the embedded (or filesystem-overridden)
//! WebUI static files served at the root path. The API remains accessible
//! under `/api/v1/`.
//!
//! ## Port Discovery and PID File
//!
//! The webui server uses a PID file to enable process sharing between multiple
//! clients (Electron app, CLI tools, browser). On startup:
//!
//! 1. If `--port` is specified, use that port (fail if unavailable)
//! 2. Otherwise, find an available port starting from the default (3001)
//! 3. Write a PID file with process info after binding successfully
//! 4. Clean up the PID file on graceful shutdown (SIGTERM/SIGINT)
//!
//! PID file locations:
//! - macOS: `~/Library/Application Support/agent-harbor/webui.pid`
//! - Linux: `~/.local/share/agent-harbor/webui.pid`
//! - Windows: `%APPDATA%\agent-harbor\webui.pid`
//!
//! ## Usage
//!
//! ```bash
//! # Start with dynamic port discovery (recommended)
//! ah webui
//!
//! # Serve from a local build directory (development workflow)
//! AH_WEBUI_DIR=./webui/app/dist/client ah webui
//!
//! # Specify host and fixed port
//! ah webui --host 0.0.0.0 --port 8080
//!
//! # Open the browser automatically
//! ah webui --open
//! ```

use anyhow::{Context, Result, bail};
use chrono::Utc;
use clap::Args;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::signal;
use tracing::{info, warn};

/// Default port to start searching from when no port is specified.
const DEFAULT_PORT: u16 = 3001;

/// Maximum number of ports to try before giving up.
const MAX_PORT_ATTEMPTS: u16 = 100;

/// PID file contents, serialized as JSON.
///
/// This structure is written to the PID file after the server successfully binds
/// to a port. Clients can read this file to discover the running server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PidFileContents {
    /// Process ID of the running server.
    pub pid: u32,
    /// Port the server is listening on.
    pub port: u16,
    /// Host address the server is bound to.
    pub host: String,
    /// Timestamp when the server started (ISO 8601 format).
    pub started_at: String,
}

/// Arguments for the `ah webui` subcommand.
#[derive(Args, Debug, Clone)]
#[command(about = "Start the Agent Harbor WebUI server")]
pub struct WebuiArgs {
    /// Host address to bind to.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: IpAddr,

    /// Port to listen on. If not specified, finds an available port starting from 3001.
    #[arg(long)]
    pub port: Option<u16>,

    /// Open the WebUI in the default browser after starting.
    #[arg(long)]
    pub open: bool,
}

impl WebuiArgs {
    /// Run the webui server.
    pub async fn run(self) -> Result<()> {
        // Determine port: use specified port or find an available one
        let port = match self.port {
            Some(p) => {
                // User specified a port, verify it's available
                if !is_port_available(self.host, p) {
                    bail!(
                        "Port {} is not available on {}. Another process may be using it.",
                        p,
                        self.host
                    );
                }
                p
            }
            None => {
                // Find an available port starting from the default
                find_available_port(self.host, DEFAULT_PORT)?
            }
        };

        let bind_addr: SocketAddr = (self.host, port).into();

        // Write PID file before starting the server
        let pid_file_path = get_pid_file_path()?;
        write_pid_file(&pid_file_path, port, &self.host.to_string())?;

        // Set up shutdown flag for cleanup
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let shutdown_flag_clone = shutdown_flag.clone();
        let pid_file_path_clone = pid_file_path.clone();

        // Spawn signal handler for cleanup
        tokio::spawn(async move {
            wait_for_shutdown_signal().await;
            shutdown_flag_clone.store(true, Ordering::SeqCst);
            // Clean up PID file on shutdown signal
            if let Err(e) = remove_pid_file(&pid_file_path_clone) {
                warn!("Failed to remove PID file on shutdown: {}", e);
            }
        });

        let config = ah_rest_server::ServerConfig {
            bind_addr,
            // Enable CORS for development convenience (the webui and API are
            // co-located, but dev tools sometimes send cross-origin requests).
            enable_cors: true,
            // Enable the webui static asset serving.
            enable_webui: true,
            ..ah_rest_server::ServerConfig::default()
        };

        let url = format!("http://{}", bind_addr);
        info!("Starting Agent Harbor WebUI at {}", url);
        info!("PID file written to: {}", pid_file_path.display());

        // Print the URL to stdout so users (and scripts) can find it easily.
        #[allow(clippy::disallowed_methods)]
        {
            println!("Agent Harbor WebUI: {}", url);
        }

        if self.open {
            // Best-effort browser open; don't fail the server if this doesn't work.
            if let Err(err) = open_browser(&url) {
                warn!("Could not open browser: {}", err);
            }
        }

        let server = ah_rest_server::Server::new(config).await?;
        let result = server.run().await;

        // Clean up PID file on normal exit (if not already cleaned up by signal handler)
        if !shutdown_flag.load(Ordering::SeqCst) {
            if let Err(e) = remove_pid_file(&pid_file_path) {
                warn!("Failed to remove PID file: {}", e);
            }
        }

        result.map_err(Into::into)
    }
}

/// Get the platform-specific path for the PID file.
///
/// - macOS: `~/Library/Application Support/agent-harbor/webui.pid`
/// - Linux: `~/.local/share/agent-harbor/webui.pid`
/// - Windows: `%APPDATA%\agent-harbor\webui.pid`
pub fn get_pid_file_path() -> Result<PathBuf> {
    // dirs::data_dir() returns the platform-specific data directory:
    // - macOS: ~/Library/Application Support
    // - Linux: ~/.local/share (or $XDG_DATA_HOME)
    // - Windows: %APPDATA% (e.g., C:\Users\<User>\AppData\Roaming)
    #[cfg(target_os = "macos")]
    let base_dir = dirs::data_dir()
        .or_else(|| dirs::home_dir().map(|p| p.join("Library").join("Application Support")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));

    #[cfg(target_os = "linux")]
    let base_dir = dirs::data_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")));

    #[cfg(target_os = "windows")]
    let base_dir =
        dirs::data_dir().unwrap_or_else(|| PathBuf::from("C:\\Users\\Default\\AppData\\Roaming"));

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let base_dir = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));

    let dir = base_dir.join("agent-harbor");
    Ok(dir.join("webui.pid"))
}

/// Write the PID file with server information.
///
/// Creates the parent directory if it doesn't exist and writes the PID file
/// atomically (write to temp file, then rename).
fn write_pid_file(path: &PathBuf, port: u16, host: &str) -> Result<()> {
    // Ensure parent directory exists
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory: {}", parent.display()))?;
    }

    let contents = PidFileContents {
        pid: std::process::id(),
        port,
        host: host.to_string(),
        started_at: Utc::now().to_rfc3339(),
    };

    let json =
        serde_json::to_string_pretty(&contents).context("Failed to serialize PID file contents")?;

    // Write atomically: write to temp file, then rename
    let temp_path = path.with_extension("pid.tmp");
    fs::write(&temp_path, &json)
        .with_context(|| format!("Failed to write temp PID file: {}", temp_path.display()))?;

    fs::rename(&temp_path, path)
        .with_context(|| format!("Failed to rename PID file to: {}", path.display()))?;

    info!("PID file created: {}", path.display());
    Ok(())
}

/// Remove the PID file.
fn remove_pid_file(path: &PathBuf) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => {
            info!("PID file removed: {}", path.display());
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // File already removed, that's fine
            Ok(())
        }
        Err(e) => Err(e).with_context(|| format!("Failed to remove PID file: {}", path.display())),
    }
}

/// Read and parse the PID file if it exists.
pub fn read_pid_file(path: &PathBuf) -> Result<Option<PidFileContents>> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            let parsed: PidFileContents = serde_json::from_str(&contents)
                .with_context(|| format!("Failed to parse PID file: {}", path.display()))?;
            Ok(Some(parsed))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Failed to read PID file: {}", path.display())),
    }
}

/// Check if a specific port is available on the given host.
fn is_port_available(host: IpAddr, port: u16) -> bool {
    TcpListener::bind((host, port)).is_ok()
}

/// Find an available port starting from `start_port` and incrementing.
///
/// Tries up to `MAX_PORT_ATTEMPTS` ports before giving up.
fn find_available_port(host: IpAddr, start_port: u16) -> Result<u16> {
    for offset in 0..MAX_PORT_ATTEMPTS {
        let port = start_port.saturating_add(offset);
        if is_port_available(host, port) {
            if offset > 0 {
                info!(
                    "Port {} was unavailable, using port {} instead",
                    start_port, port
                );
            }
            return Ok(port);
        }
    }

    bail!(
        "Could not find an available port in range {}-{}",
        start_port,
        start_port.saturating_add(MAX_PORT_ATTEMPTS - 1)
    )
}

/// Wait for SIGTERM or SIGINT (Ctrl+C) signal.
async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c().await.expect("Failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("Failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {
            info!("Received Ctrl+C, shutting down...");
        }
        () = terminate => {
            info!("Received SIGTERM, shutting down...");
        }
    }
}

/// Attempt to open a URL in the user's default browser.
///
/// Uses platform-specific commands (`open` on macOS, `xdg-open` on Linux,
/// `start` on Windows).
fn open_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd").args(["/C", "start", url]).spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn test_is_port_available() {
        // Port 0 should always be "available" (OS assigns ephemeral port)
        // But we can't actually test availability without binding
        let host = IpAddr::V4(Ipv4Addr::LOCALHOST);

        // Bind to a port and verify it's no longer available
        let listener = TcpListener::bind((host, 0)).unwrap();
        let bound_port = listener.local_addr().unwrap().port();

        // The bound port should not be available
        assert!(!is_port_available(host, bound_port));

        // Drop the listener
        drop(listener);

        // Now it should be available again
        assert!(is_port_available(host, bound_port));
    }

    #[test]
    fn test_find_available_port() {
        let host = IpAddr::V4(Ipv4Addr::LOCALHOST);

        // Should find an available port
        let port = find_available_port(host, 50000).unwrap();
        assert!(port >= 50000);
        assert!(port < 50000 + MAX_PORT_ATTEMPTS);
    }

    #[test]
    fn test_pid_file_path() {
        let path = get_pid_file_path().unwrap();
        assert!(path.ends_with("webui.pid"));
        assert!(path.to_string_lossy().contains("agent-harbor"));
    }

    #[test]
    fn test_pid_file_contents_serialization() {
        let contents = PidFileContents {
            pid: 12345,
            port: 3001,
            host: "127.0.0.1".to_string(),
            started_at: "2024-01-15T10:30:00Z".to_string(),
        };

        let json = serde_json::to_string(&contents).unwrap();
        let parsed: PidFileContents = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.pid, 12345);
        assert_eq!(parsed.port, 3001);
        assert_eq!(parsed.host, "127.0.0.1");
    }

    #[test]
    fn test_write_and_read_pid_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let pid_path = temp_dir.path().join("agent-harbor").join("webui.pid");

        // Write PID file
        write_pid_file(&pid_path, 3001, "127.0.0.1").unwrap();

        // Read it back
        let contents = read_pid_file(&pid_path).unwrap().unwrap();
        assert_eq!(contents.port, 3001);
        assert_eq!(contents.host, "127.0.0.1");
        assert_eq!(contents.pid, std::process::id());

        // Remove it
        remove_pid_file(&pid_path).unwrap();

        // Should return None now
        assert!(read_pid_file(&pid_path).unwrap().is_none());
    }
}

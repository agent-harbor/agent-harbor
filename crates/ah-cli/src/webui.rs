// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah webui` subcommand
//!
//! Starts the REST API server with the embedded (or filesystem-overridden)
//! WebUI static files served at the root path. The API remains accessible
//! under `/api/v1/`.
//!
//! ## Usage
//!
//! ```bash
//! # Serve embedded webui assets (from the binary)
//! ah webui
//!
//! # Serve from a local build directory (development workflow)
//! AH_WEBUI_DIR=./webui/app/dist/client ah webui
//!
//! # Specify host and port
//! ah webui --host 0.0.0.0 --port 8080
//!
//! # Open the browser automatically
//! ah webui --open
//! ```

use anyhow::Result;
use clap::Args;
use std::net::{IpAddr, SocketAddr};
use tracing::info;

/// Arguments for the `ah webui` subcommand.
#[derive(Args, Debug, Clone)]
#[command(about = "Start the Agent Harbor WebUI server")]
pub struct WebuiArgs {
    /// Host address to bind to.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: IpAddr,

    /// Port to listen on.
    #[arg(long, default_value = "3001")]
    pub port: u16,

    /// Open the WebUI in the default browser after starting.
    #[arg(long)]
    pub open: bool,
}

impl WebuiArgs {
    /// Run the webui server.
    pub async fn run(self) -> Result<()> {
        let bind_addr: SocketAddr = (self.host, self.port).into();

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

        // Print the URL to stdout so users (and scripts) can find it easily.
        #[allow(clippy::disallowed_methods)]
        {
            println!("Agent Harbor WebUI: {}", url);
        }

        if self.open {
            // Best-effort browser open; don't fail the server if this doesn't work.
            if let Err(err) = open_browser(&url) {
                tracing::warn!("Could not open browser: {}", err);
            }
        }

        let server = ah_rest_server::Server::new(config).await?;
        server.run().await?;
        Ok(())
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

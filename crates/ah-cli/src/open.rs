// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Editor URI open helpers.

use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

#[derive(Debug, Clone, Args)]
pub struct OpenArgs {
    #[command(subcommand)]
    pub command: OpenCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum OpenCommand {
    /// Open an Agent Harbor URI in the most-recently-focused Neovim instance.
    Vim(OpenVimArgs),
}

#[derive(Debug, Clone, Args)]
pub struct OpenVimArgs {
    /// Agent Harbor URI to open.
    pub uri: String,
    /// Override the Neovim RPC listen address. Defaults to $NVIM_LISTEN_ADDRESS.
    #[arg(long)]
    pub server: Option<String>,
}

impl OpenArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            OpenCommand::Vim(args) => args.run(),
        }
    }
}

impl OpenVimArgs {
    fn run(self) -> Result<()> {
        if !self.uri.starts_with("agent-harbor://") {
            bail!("ah open vim only accepts agent-harbor:// URLs");
        }
        if self.uri.contains("?host=")
            || self.uri.contains("&host=")
            || self.uri.contains("?token=")
            || self.uri.contains("&token=")
        {
            bail!("cross-machine agent-harbor host/token URLs are not supported locally");
        }

        let server = self
            .server
            .or_else(|| std::env::var("NVIM_LISTEN_ADDRESS").ok())
            .filter(|value| !value.trim().is_empty())
            .context("NVIM_LISTEN_ADDRESS is not set; cannot attach to a running Neovim")?;
        let uri_json = serde_json::to_string(&self.uri)?;
        let expr = format!("luaeval(\"require('agent-harbor.uri').open(_A)\", {uri_json})");
        let output = Command::new("nvim")
            .args(["--server", &server, "--remote-expr", &expr])
            .output()
            .context("running nvim --server for ah open vim")?;
        if output.status.success() {
            return Ok(());
        }
        bail!(
            "nvim --server failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Editor URI open helpers.

use ah_process_output::ReliableOutput;
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use crate::config::Config;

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
    pub async fn run(self, config: &Config) -> Result<()> {
        match self.command {
            OpenCommand::Vim(args) => args.run(config).await,
        }
    }
}

/// Whether `uri` is an `agent-harbor://shared/<id>?…` share link — the only
/// agent-harbor action that carries a cross-machine session share (and therefore
/// a `host=` origin and/or a capability token). Every other action stays a
/// local-only editor open. Detection is by the parsed scheme + `shared` authority
/// so a query-string `shared` value elsewhere can never masquerade as the action.
fn is_ah_shared_link(uri: &str) -> bool {
    url::Url::parse(uri)
        .ok()
        .filter(|u| u.scheme() == "agent-harbor")
        .and_then(|u| u.host_str().map(|host| host == "shared"))
        .unwrap_or(false)
}

impl OpenVimArgs {
    async fn run(self, config: &Config) -> Result<()> {
        if !self.uri.starts_with("agent-harbor://") {
            bail!("ah open vim only accepts agent-harbor:// URLs");
        }

        // A `agent-harbor://shared/<id>?st=<token>[&host=<origin>]` link is a
        // cross-machine session share, not a local editor location: route it to
        // the terminal joiner (`ah session join`) BEFORE the generic host/token
        // bail below. This is the *only* agent-harbor action that gains
        // cross-machine (host/token) support; the origin comes from the link's
        // `host=` param, else the configured `remote-server`. Any other action
        // carrying a host/token still hits the local-only refusal.
        if is_ah_shared_link(&self.uri) {
            return crate::session_cmd::join_from_open_url(config, self.uri).await;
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
            .reliable_output()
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

#[cfg(test)]
mod tests {
    use super::is_ah_shared_link;

    #[test]
    #[serial_test::parallel(env)]
    fn shared_action_links_route_to_the_joiner() {
        // The share action — with a host, a bare token, or neither — is a
        // cross-machine session share and must be recognized for joiner routing.
        assert!(is_ah_shared_link(
            "agent-harbor://shared/01ABCSESSION?st=tok&host=https://ah.example.com"
        ));
        assert!(is_ah_shared_link(
            "agent-harbor://shared/01ABCSESSION?st=tok"
        ));
        assert!(is_ah_shared_link("agent-harbor://shared/01ABCSESSION"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn non_shared_agent_harbor_actions_stay_local() {
        // Every other action stays a local editor open (and keeps the generic
        // host/token refusal), even when it carries a token/host query param.
        assert!(!is_ah_shared_link(
            "agent-harbor://file/src/main.rs?token=abc"
        ));
        assert!(!is_ah_shared_link(
            "agent-harbor://open/foo?host=https://ah.example.com"
        ));
        // A `shared` value elsewhere in the URL is not the action authority.
        assert!(!is_ah_shared_link("agent-harbor://file/shared?st=tok"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn non_agent_harbor_uris_are_not_shared_links() {
        assert!(!is_ah_shared_link(
            "https://ah.example.com/s/01ABCSESSION?st=t"
        ));
        assert!(!is_ah_shared_link("not a url"));
    }
}

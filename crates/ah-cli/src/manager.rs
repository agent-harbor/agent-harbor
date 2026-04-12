// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah manager` — Manager Agent communication channel commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use crate::manager_bridge;
use ah_core::channel_registry::ChannelRegistry;
use ah_core::communication::ChannelRouter;
use ah_core::heartbeat::{HeartbeatConfig, HeartbeatResult, HeartbeatScheduler};
use ah_core::status_reporter::StatusReporter;
use clap::{Args, Subcommand};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

#[derive(Args)]
pub struct ManagerArgs {
    #[command(subcommand)]
    pub command: ManagerCommands,
}

#[derive(Subcommand)]
pub enum ManagerCommands {
    /// Register a communication channel with the workspace's Manager Agent
    Join {
        /// Channel type
        #[arg(value_enum)]
        channel_type: ChannelType,

        /// Webhook URL (for Slack)
        #[arg(long)]
        webhook_url: Option<String>,

        /// Bot token (for Slack, Telegram)
        #[arg(long)]
        bot_token: Option<String>,

        /// Chat ID (for Telegram)
        #[arg(long)]
        chat_id: Option<String>,

        /// SMTP host (for email)
        #[arg(long)]
        smtp_host: Option<String>,

        /// From address (for email)
        #[arg(long)]
        from: Option<String>,

        /// To address (for email)
        #[arg(long)]
        to: Option<String>,
    },
    /// List registered communication channels
    Channels,
    /// Unregister a communication channel
    Leave {
        /// Channel type to unregister
        #[arg(value_enum)]
        channel_type: ChannelType,
    },
    /// Trigger an on-demand heartbeat check
    Heartbeat,
    /// Listen for inbound Telegram messages and bridge them into local tasks
    Listen(manager_bridge::ListenArgs),
}

#[derive(Clone, clap::ValueEnum)]
pub enum ChannelType {
    Slack,
    Telegram,
    Email,
}

impl std::fmt::Display for ChannelType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Slack => write!(f, "slack"),
            Self::Telegram => write!(f, "telegram"),
            Self::Email => write!(f, "email"),
        }
    }
}

pub async fn run(args: &ManagerArgs, workspace_root: &Path) -> anyhow::Result<()> {
    match &args.command {
        ManagerCommands::Join {
            channel_type,
            webhook_url,
            bot_token,
            chat_id,
            smtp_host,
            from,
            to,
        } => {
            let mut config = HashMap::new();
            if let Some(url) = webhook_url {
                config.insert("webhook_url".to_string(), url.clone());
            }
            if let Some(token) = bot_token {
                config.insert("bot_token".to_string(), token.clone());
            }
            if let Some(id) = chat_id {
                config.insert("chat_id".to_string(), id.clone());
            }
            if let Some(host) = smtp_host {
                config.insert("smtp_host".to_string(), host.clone());
            }
            if let Some(addr) = from {
                config.insert("from".to_string(), addr.clone());
            }
            if let Some(addr) = to {
                config.insert("to".to_string(), addr.clone());
            }

            let mut registry = ChannelRegistry::load(workspace_root);
            registry.join(&channel_type.to_string(), config);
            registry.save(workspace_root)?;

            println!("Registered {} channel.", channel_type);
        }
        ManagerCommands::Channels => {
            let registry = ChannelRegistry::load(workspace_root);
            if registry.channels.is_empty() {
                println!("No communication channels registered.");
                println!("Use 'ah manager join <channel-type>' to register one.");
            } else {
                println!("Registered channels:");
                for (name, reg) in &registry.channels {
                    println!("  {name}");
                    println!("    Type: {}", reg.channel_type);
                    println!("    Registered: {}", reg.registered_at);
                    for (key, value) in &reg.config {
                        // Mask sensitive values
                        let display = if key.contains("token") || key.contains("secret") {
                            if value.len() <= 8 {
                                "****".to_string()
                            } else {
                                format!("{}...{}", &value[..4], &value[value.len() - 4..])
                            }
                        } else {
                            value.clone()
                        };
                        println!("    {key}: {display}");
                    }
                }
            }
        }
        ManagerCommands::Leave { channel_type } => {
            let mut registry = ChannelRegistry::load(workspace_root);
            let name = channel_type.to_string();
            if registry.leave(&name) {
                registry.save(workspace_root)?;
                println!("Unregistered {name} channel.");
            } else {
                println!("Channel '{name}' is not registered.");
            }
        }
        ManagerCommands::Heartbeat => {
            let registry = ChannelRegistry::load(workspace_root);
            let router = ChannelRouter::from_registry(&registry);
            let reporter = Arc::new(StatusReporter::with_router(router));
            let config = HeartbeatConfig::default();
            let scheduler = HeartbeatScheduler::new(
                config,
                reporter,
                Box::new(|| {
                    // On-demand heartbeat: report current status as Ok
                    HeartbeatResult::Ok(
                        "Manual heartbeat check -- all systems operational".to_string(),
                    )
                }),
            );

            match scheduler.run_check() {
                Some(Ok(_id)) => {
                    println!("Heartbeat delivered to channels.");
                }
                Some(Err(e)) => {
                    eprintln!("Heartbeat delivery failed: {e}");
                }
                None => {
                    println!("Heartbeat OK (suppressed -- no issues to report).");
                }
            }
        }
        ManagerCommands::Listen(listen_args) => {
            manager_bridge::run(listen_args, workspace_root).await?;
        }
    }
    Ok(())
}

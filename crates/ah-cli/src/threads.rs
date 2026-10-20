// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah threads` — list and download existing chat/research threads.
//!
//! Where `ah ask` starts (or continues) a conversation, `ah threads` inspects
//! the conversation *history* of a provider profile:
//!
//! - `ah threads list --service <svc>` enumerates the threads shown in the
//!   provider's history sidebar (id, title, last-updated when available).
//! - `ah threads get --service <svc> --session <id> -o <file>` opens one
//!   conversation and extracts its full content as Markdown.
//!
//! Both drive the same Electron browser automation as `ah ask`, reusing the
//! adapters' sidebar-enumeration and conversation-navigation code. Unlike
//! `ah ask`, `ah threads` never falls into an interactive login: an
//! unauthenticated profile fails fast (use `ah desktop login-session` to sign
//! in first).

use crate::cloud_coding::{self, ChatService};
use crate::display_session::DisplaySession;
use agent_browser_profiles::resolve_profile_dir;
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use std::path::PathBuf;

/// Top-level `ah threads` arguments.
#[derive(Args, Clone)]
#[command(
    about = "List and download existing chat/research threads from a provider profile",
    after_help = r#"EXAMPLES:
    # List recent ChatGPT threads
    ah threads list --service chatgpt

    # List Gemini threads as JSON
    ah threads list --service gemini --json

    # Download one conversation to a file
    ah threads get --service chatgpt --session <id> -o thread.md

NOTE:
    `ah threads` never performs an interactive login. If the profile is not
    authenticated it fails fast — run `ah desktop login-session --service <svc>`
    to sign in first.
"#
)]
pub struct ThreadsArgs {
    #[command(subcommand)]
    pub command: ThreadsCommands,
}

/// `ah threads` subcommands.
#[derive(Subcommand, Clone)]
pub enum ThreadsCommands {
    /// List existing threads from the provider's history sidebar.
    List(ThreadsListArgs),
    /// Download the full content of one conversation thread.
    Get(ThreadsGetArgs),
    /// Backfill conversation threads into the local encrypted chat history store.
    Backfill(crate::chat_history_cmd::ChatHistoryBackfillArgs),
}

/// Arguments shared by both subcommands for locating the browser profile.
#[derive(Args, Clone)]
pub struct CommonThreadsArgs {
    /// Chat service to inspect (chatgpt, claude, gemini, grok).
    #[arg(long, value_name = "SERVICE")]
    pub service: ChatService,

    /// Browser profile to use (defaults to the best authenticated profile for
    /// the service, then the `default` profile).
    #[arg(long, value_name = "NAME")]
    pub browser_profile: Option<String>,

    /// Fail fast instead of ever prompting for login. `ah threads` never logs
    /// in interactively, so this is the default behavior; the flag is accepted
    /// for explicitness and scripting.
    #[arg(long)]
    pub non_interactive: bool,

    /// Per-request timeout in seconds.
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,
}

/// Arguments for `ah threads list`.
#[derive(Args, Clone)]
pub struct ThreadsListArgs {
    #[command(flatten)]
    pub common: CommonThreadsArgs,

    /// Maximum number of threads to list.
    #[arg(long, value_name = "N")]
    pub limit: Option<u64>,

    /// JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah threads get`.
#[derive(Args, Clone)]
pub struct ThreadsGetArgs {
    #[command(flatten)]
    pub common: CommonThreadsArgs,

    /// Conversation id to download (as surfaced by `ah threads list` or a prior
    /// `ah ask` on stderr / `--json`).
    #[arg(long, value_name = "ID")]
    pub session: String,

    /// Write the conversation to this file instead of stdout.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,
}

impl ThreadsArgs {
    /// Execute the `ah threads` command. `config` is the resolved configuration;
    /// the backfill's stale-session check reads the vault relay settings from it.
    pub async fn run(self, config: &crate::config::ConfigResult) -> Result<()> {
        match self.command {
            ThreadsCommands::List(args) => args.run().await,
            ThreadsCommands::Get(args) => args.run().await,
            ThreadsCommands::Backfill(args) => {
                crate::chat_history_cmd::execute_backfill(args, config).await
            }
        }
    }
}

/// Resolve the browser-profile directory to drive for a service.
///
/// An explicit `--browser-profile` wins; otherwise the default profile for the
/// current environment is used. The RPC verifies authentication and fails fast
/// when the resolved profile is not signed in.
fn resolve_profile_path(
    service: ChatService,
    browser_profile: Option<&str>,
) -> Result<std::path::PathBuf> {
    // Explicit profile, or the environment default profile.
    let dir = resolve_profile_dir(browser_profile).with_context(|| {
        format!(
            "Failed to resolve browser profile{} for service {}",
            browser_profile.map(|p| format!(" '{}'", p)).unwrap_or_default(),
            service
        )
    })?;
    Ok(dir)
}

impl ThreadsListArgs {
    #[allow(clippy::disallowed_methods)]
    async fn run(self) -> Result<()> {
        let service = self.common.service;
        let profile_path = resolve_profile_path(service, self.common.browser_profile.as_deref())?;
        let timeout = self.common.timeout.unwrap_or(120);

        // Run browser automation off the async runtime (synchronous stdio RPC).
        let json = self.json;
        let limit = self.limit;
        let threads = tokio::task::spawn_blocking(move || -> Result<_> {
            let display_session = DisplaySession::ensure()?;
            cloud_coding::list_threads(service, &profile_path, limit, timeout, &display_session)
        })
        .await
        .context("threads list task join error")??;

        if json {
            let value = serde_json::json!({
                "service": service.to_string(),
                "threads": threads,
            });
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else if threads.is_empty() {
            eprintln!("No threads found for {service}.");
        } else {
            for t in &threads {
                let title = t.title.as_deref().unwrap_or("(untitled)");
                match &t.updated_at {
                    Some(updated) => println!("{}\t{}\t{}", t.id, updated, title),
                    None => println!("{}\t{}", t.id, title),
                }
            }
        }

        Ok(())
    }
}

impl ThreadsGetArgs {
    #[allow(clippy::disallowed_methods)]
    async fn run(self) -> Result<()> {
        let service = self.common.service;
        let profile_path = resolve_profile_path(service, self.common.browser_profile.as_deref())?;
        let timeout = self.common.timeout.unwrap_or(180);
        let session = self.session.clone();

        let response = tokio::task::spawn_blocking(move || -> Result<_> {
            let display_session = DisplaySession::ensure()?;
            cloud_coding::get_thread(service, &profile_path, &session, timeout, &display_session)
        })
        .await
        .context("threads get task join error")??;

        if response.content.trim().is_empty() {
            anyhow::bail!(
                "Conversation {} returned no extractable content (it may be empty, still \
                 generating, or the adapter could not read this thread's DOM).",
                self.session
            );
        }

        // Prepend a small header so the downloaded file is self-describing.
        let mut out = String::new();
        if let Some(title) = response.title.as_deref().filter(|t| !t.is_empty()) {
            out.push_str(&format!("# {title}\n\n"));
        }
        if let Some(url) = response.url.as_deref() {
            out.push_str(&format!("<!-- {} — {} -->\n\n", service, url));
        }
        out.push_str(&response.content);
        if !out.ends_with('\n') {
            out.push('\n');
        }

        if let Some(path) = &self.output {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).ok();
                }
            }
            std::fs::write(path, &out)
                .with_context(|| format!("Failed to write to {}", path.display()))?;
            eprintln!("Written to {}", path.display());
        } else {
            println!("{out}");
        }

        Ok(())
    }
}

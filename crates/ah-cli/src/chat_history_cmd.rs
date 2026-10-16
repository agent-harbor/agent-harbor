// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah chat-history` — backfill, list, search, inspect, and check status of the
//! local zstd-compressed, AEAD-encrypted chat history database (`daemon.sqlite`).

use std::collections::BTreeMap;
use std::path::Path;

use agent_browser_profiles::{resolve_base_dir, resolve_profile_dir, validate_profile_name};
use ah_local_db::chat_history::{
    BackfillSyncPlanner, ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatOriginFilter,
    ChatRole, ChatSearchQuery, ChatSurface, ChatTurn, DecryptedChatSession,
    EncryptedChatHistoryStore, ProviderThreadSummary, SessionKindFilter, UpsertChatSessionRequest,
};
use anyhow::{Context, Result};
use chrono::Utc;
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::cloud_coding::{self, ChatService};
use crate::display_session::DisplaySession;

/// Top-level `ah chat-history` CLI arguments.
#[derive(Args, Clone, Debug)]
#[command(
    about = "Backfill, list, search, and inspect the encrypted local chat history database",
    after_help = r#"EXAMPLES:
    # Backfill chat history across all providers and authenticated browser profiles
    ah chat-history backfill --service all --browser-profile all

    # Backfill a specific provider and email-named profile
    ah chat-history backfill --service gemini --browser-profile alice@example.com

    # List stored human conversations in the encrypted store
    ah chat-history list

    # Search encrypted conversations using the two-tier HMAC blind index + BM25 ranker
    ah chat-history search "Rust async trait"

    # Show a specific decrypted conversation transcript
    ah chat-history show gemini:alice@example.com:f081e451e9e11234

    # Inspect database statistics and per-(provider, profile) sync cursors
    ah chat-history status
"#
)]
pub struct ChatHistoryArgs {
    #[command(subcommand)]
    pub command: ChatHistoryCommands,
}

/// Subcommands under `ah chat-history`.
#[derive(Subcommand, Clone, Debug)]
pub enum ChatHistoryCommands {
    /// Download and index existing conversations from authenticated browser profiles
    /// into the local encrypted chat history store.
    Backfill(ChatHistoryBackfillArgs),
    /// List encrypted chat or coding sessions stored in the local database.
    List(ChatHistoryListArgs),
    /// Search encrypted chat and coding sessions via the HMAC blind index and BM25 ranker.
    Search(ChatHistorySearchArgs),
    /// Decrypt and display the full transcript of a stored session.
    Show(ChatHistoryShowArgs),
    /// Show encrypted chat history store statistics and backfill cursor status.
    Status(ChatHistoryStatusArgs),
}

/// Arguments for `ah chat-history backfill` (and `ah threads backfill`).
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryBackfillArgs {
    /// Chat service to backfill (`chatgpt`, `claude`, `gemini`, `grok`, or `all`).
    #[arg(long, default_value = "all", value_name = "SERVICE")]
    pub service: String,

    /// Browser profile to backfill (profile name, account email, or `all`).
    #[arg(long, default_value = "all", value_name = "NAME")]
    pub browser_profile: String,

    /// Maximum number of conversations to extract per `(service, profile)` sweep.
    #[arg(long, default_value_t = 200, value_name = "N")]
    pub limit: u64,

    /// Re-extract and overwrite conversations even if already stored in the database.
    #[arg(long)]
    pub force: bool,

    /// Per-(service, profile) browser automation timeout in seconds.
    #[arg(long, default_value_t = 240, value_name = "SECONDS")]
    pub timeout: u64,

    /// Output structured JSON summary.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah chat-history list`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryListArgs {
    /// Filter by provider (`chatgpt`, `claude`, `gemini`, `grok`, `coding`, or `all`).
    #[arg(long, value_name = "SERVICE")]
    pub service: Option<String>,

    /// Filter by browser profile name or account email.
    #[arg(long, value_name = "NAME")]
    pub browser_profile: Option<String>,

    /// Filter by origin (`human`, `agent-ask`, or `all`).
    #[arg(long, default_value = "human", value_name = "ORIGIN")]
    pub origin: String,

    /// Filter by session kind (`chat`, `coding`, or `all`).
    #[arg(long, default_value = "chat", value_name = "KIND")]
    pub kind: String,

    /// Maximum number of sessions to return.
    #[arg(long, default_value_t = 50, value_name = "N")]
    pub limit: usize,

    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah chat-history search`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistorySearchArgs {
    /// Search query (keywords, phrase, or substring).
    #[arg(value_name = "QUERY")]
    pub query: String,

    /// Filter by provider (`chatgpt`, `claude`, `gemini`, `grok`, `coding`, or `all`).
    #[arg(long, value_name = "SERVICE")]
    pub service: Option<String>,

    /// Filter by browser profile name or account email.
    #[arg(long, value_name = "NAME")]
    pub browser_profile: Option<String>,

    /// Filter by origin (`human`, `agent-ask`, or `all`).
    #[arg(long, default_value = "human", value_name = "ORIGIN")]
    pub origin: String,

    /// Filter by session kind (`chat`, `coding`, or `all`).
    #[arg(long, default_value = "all", value_name = "KIND")]
    pub kind: String,

    /// Maximum number of ranked search hits to return.
    #[arg(long, default_value_t = 20, value_name = "N")]
    pub limit: usize,

    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah chat-history show`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryShowArgs {
    /// Full `session_id` (e.g. `gemini:default:c_123`) or provider conversation ID.
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,

    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah chat-history status`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryStatusArgs {
    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSweepReport {
    pub provider: String,
    pub profile_name: String,
    pub account_email: Option<String>,
    pub status: String,
    pub discovered_count: usize,
    pub synced_count: usize,
    pub skipped_existing_count: usize,
    pub error: Option<String>,
}

impl ChatHistoryArgs {
    pub async fn run(self, global_json: bool) -> Result<()> {
        match self.command {
            ChatHistoryCommands::Backfill(mut args) => {
                if global_json {
                    args.json = true;
                }
                execute_backfill(args).await
            }
            ChatHistoryCommands::List(mut args) => {
                if global_json {
                    args.json = true;
                }
                execute_list(args).await
            }
            ChatHistoryCommands::Search(mut args) => {
                if global_json {
                    args.json = true;
                }
                execute_search(args).await
            }
            ChatHistoryCommands::Show(mut args) => {
                if global_json {
                    args.json = true;
                }
                execute_show(args).await
            }
            ChatHistoryCommands::Status(mut args) => {
                if global_json {
                    args.json = true;
                }
                execute_status(args).await
            }
        }
    }
}

fn parse_origin_filter(raw: &str) -> Result<ChatOriginFilter> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "human" | "human-only" | "human_only" => Ok(ChatOriginFilter::HumanOnly),
        "agent-ask" | "agent_ask" | "agent" | "agent-only" => Ok(ChatOriginFilter::AgentAskOnly),
        "all" | "both" => Ok(ChatOriginFilter::All),
        other => anyhow::bail!(
            "Invalid --origin '{}': expected 'human', 'agent-ask', or 'all'",
            other
        ),
    }
}

fn resolve_services(raw: &str) -> Result<Vec<ChatService>> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed == "all" || trimmed == "*" {
        return Ok(vec![
            ChatService::ChatGpt,
            ChatService::Claude,
            ChatService::Gemini,
            ChatService::Grok,
        ]);
    }
    let mut services = Vec::new();
    for part in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let svc = match part {
            "chatgpt" | "openai" => ChatService::ChatGpt,
            "claude" | "anthropic" => ChatService::Claude,
            "gemini" | "google" => ChatService::Gemini,
            "grok" | "xai" => ChatService::Grok,
            other => anyhow::bail!(
                "Unknown chat service '{}': expected chatgpt, claude, gemini, grok, or all",
                other
            ),
        };
        if !services.contains(&svc) {
            services.push(svc);
        }
    }
    if services.is_empty() {
        anyhow::bail!("No chat services specified");
    }
    Ok(services)
}

fn resolve_profiles(raw: &str) -> Result<Vec<(String, std::path::PathBuf)>> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("all") || trimmed == "*" {
        let base_dir = resolve_base_dir()
            .map_err(|e| anyhow::anyhow!("Failed to resolve browser profiles base dir: {e}"))?;
        let mut profiles: Vec<(String, std::path::PathBuf)> = Vec::new();
        if base_dir.exists() {
            for entry in std::fs::read_dir(&base_dir)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if validate_profile_name(name).is_ok() {
                    profiles.push((name.to_string(), path));
                }
            }
        }
        profiles.sort_by(|a, b| {
            if a.0 == "default" {
                std::cmp::Ordering::Less
            } else if b.0 == "default" {
                std::cmp::Ordering::Greater
            } else {
                a.0.cmp(&b.0)
            }
        });
        return Ok(profiles);
    }

    let mut out = Vec::new();
    for part in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let dir = resolve_profile_dir(Some(part))
            .map_err(|e| anyhow::anyhow!("Failed to resolve browser profile '{}': {e}", part))?;
        out.push((part.to_string(), dir));
    }
    Ok(out)
}

/// Read the configured account email for `(profile_path, provider)` from
/// `<profile_path>/metadata.json`, if present.
fn read_profile_metadata_email(profile_path: &Path, provider: &str) -> Option<String> {
    let meta_path = profile_path.join("metadata.json");
    let raw = std::fs::read_to_string(meta_path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    if let Some(prov_email) = val
        .get("providerEmails")
        .and_then(|m| m.get(provider))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(prov_email.to_string());
    }
    if let Some(email) = val
        .get("email")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(email.to_string());
    }
    None
}

/// Write back a discovered `account_email` for `provider` into `<profile_path>/metadata.json`
/// so future runs and profile inspections retain the account mapping.
fn persist_profile_metadata_email(profile_path: &Path, provider: &str, email: &str) {
    let email = email.trim();
    if email.is_empty() {
        return;
    }
    let meta_path = profile_path.join("metadata.json");
    let mut obj = std::fs::read_to_string(&meta_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    if !obj.contains_key("email") {
        obj.insert(
            "email".to_string(),
            serde_json::Value::String(email.to_string()),
        );
    }
    let prov_map = obj
        .entry("providerEmails".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if let Some(map) = prov_map.as_object_mut() {
        map.insert(
            provider.to_string(),
            serde_json::Value::String(email.to_string()),
        );
    }
    if let Ok(serialized) = serde_json::to_string_pretty(&serde_json::Value::Object(obj)) {
        let _ = std::fs::write(&meta_path, format!("{serialized}\n"));
    }
}

/// Fast check whether a Chromium/Electron profile directory contains cookies for
/// `provider`. Used when `--browser-profile all` sweeps dozens of profiles so
/// unauthenticated profiles without provider cookies do not need to spawn a
/// headless Electron instance.
fn profile_has_provider_cookies(profile_path: &Path, provider: &str) -> bool {
    let candidate_files = [
        profile_path.join("browsers").join("chromium").join("Default").join("Cookies"),
        profile_path
            .join("browsers")
            .join("chromium")
            .join("Default")
            .join("Cookies-wal"),
        profile_path.join("Default").join("Cookies"),
        profile_path.join("Default").join("Cookies-wal"),
        profile_path.join("Cookies"),
        profile_path.join("Cookies-wal"),
    ];

    let needles: &[&[u8]] = match provider {
        "chatgpt" => &[b"chatgpt.com", b"openai.com"],
        "claude" => &[b"claude.ai"],
        "gemini" => &[b"google.com"],
        "grok" => &[b"grok.com", b"x.com"],
        _ => return true,
    };

    for file in &candidate_files {
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        for needle in needles {
            if bytes.windows(needle.len()).any(|w| w == *needle) {
                return true;
            }
        }
    }
    false
}

/// Convert extracted turns (or fallback Markdown) into [`ChatTurn`] items.
fn build_chat_turns(
    extracted_turns: &[cloud_coding::BackfillExtractedTurn],
    markdown_fallback: &str,
) -> Vec<ChatTurn> {
    if !extracted_turns.is_empty() {
        return extracted_turns
            .iter()
            .enumerate()
            .map(|(idx, t)| {
                let role = match t.role.to_ascii_lowercase().as_str() {
                    "user" | "human" => ChatRole::User,
                    "system" => ChatRole::System,
                    "tool" => ChatRole::Tool,
                    _ => ChatRole::Assistant,
                };
                ChatTurn {
                    turn_index: idx as u32,
                    role,
                    content: t.content.clone(),
                    created_at: t.created_at.clone(),
                    model: None,
                }
            })
            .collect();
    }

    // Parse `## User` / `## Assistant` sections from `markdown_fallback` if present.
    let mut turns = Vec::new();
    let mut current_role: Option<ChatRole> = None;
    let mut current_lines: Vec<&str> = Vec::new();

    for line in markdown_fallback.lines() {
        let trimmed = line.trim();
        if trimmed == "## User" || trimmed == "### User" {
            if let Some(role) = current_role.take() {
                let content = current_lines.join("\n").trim().to_string();
                if !content.is_empty() {
                    turns.push(ChatTurn {
                        turn_index: turns.len() as u32,
                        role,
                        content,
                        created_at: None,
                        model: None,
                    });
                }
            }
            current_lines.clear();
            current_role = Some(ChatRole::User);
        } else if trimmed == "## Assistant" || trimmed == "### Assistant" {
            if let Some(role) = current_role.take() {
                let content = current_lines.join("\n").trim().to_string();
                if !content.is_empty() {
                    turns.push(ChatTurn {
                        turn_index: turns.len() as u32,
                        role,
                        content,
                        created_at: None,
                        model: None,
                    });
                }
            }
            current_lines.clear();
            current_role = Some(ChatRole::Assistant);
        } else if current_role.is_some() {
            if trimmed == "---" {
                continue;
            }
            current_lines.push(line);
        }
    }

    if let Some(role) = current_role.take() {
        let content = current_lines.join("\n").trim().to_string();
        if !content.is_empty() {
            turns.push(ChatTurn {
                turn_index: turns.len() as u32,
                role,
                content,
                created_at: None,
                model: None,
            });
        }
    }

    if turns.is_empty() && !markdown_fallback.trim().is_empty() {
        turns.push(ChatTurn {
            turn_index: 0,
            role: ChatRole::Assistant,
            content: markdown_fallback.trim().to_string(),
            created_at: None,
            model: None,
        });
    }

    turns
}

/// Execute `ah chat-history backfill` (also invoked by `ah threads backfill`).
#[allow(clippy::disallowed_methods)]
pub async fn execute_backfill(args: ChatHistoryBackfillArgs) -> Result<()> {
    let services = resolve_services(&args.service)?;
    let profiles = resolve_profiles(&args.browser_profile)?;
    let is_multi_sweep = services.len() > 1 || profiles.len() > 1;

    let store = EncryptedChatHistoryStore::open_default_daemon()
        .await
        .context("Failed to open encrypted chat history store")?;

    // Preload existing sessions so we can skip already-downloaded conversation IDs
    // unless `--force` is set.
    let existing_sessions = if args.force {
        Vec::new()
    } else {
        store
            .list_sessions(SessionKindFilter::Chat, ChatOriginFilter::All, None, 10_000)
            .await
            .unwrap_or_default()
    };

    let mut reports: Vec<ProfileSweepReport> = Vec::new();
    let mut total_synced = 0usize;
    let mut total_discovered = 0usize;

    for (profile_name, profile_path) in &profiles {
        for &service in &services {
            let provider = service.to_provider_string();
            let metadata_email = read_profile_metadata_email(profile_path, &provider);

            // Fast pre-check when sweeping multiple profiles/services: if the profile
            // directory has no cookies for this provider at all, skip spawning Electron.
            if is_multi_sweep && !profile_has_provider_cookies(profile_path, &provider) {
                reports.push(ProfileSweepReport {
                    provider: provider.clone(),
                    profile_name: profile_name.clone(),
                    account_email: metadata_email,
                    status: "no_cookies".to_string(),
                    discovered_count: 0,
                    synced_count: 0,
                    skipped_existing_count: 0,
                    error: None,
                });
                continue;
            }

            let skip_ids: Vec<String> = if args.force {
                Vec::new()
            } else {
                existing_sessions
                    .iter()
                    .filter(|s| s.provider == provider && s.turn_count > 0)
                    .filter_map(|s| s.provider_conversation_id.clone())
                    .collect()
            };

            if !args.json {
                eprintln!(
                    "[chat-history] Backfilling provider={} profile={}{} (skip_existing={})...",
                    provider,
                    profile_name,
                    metadata_email.as_deref().map(|e| format!(" ({e})")).unwrap_or_default(),
                    skip_ids.len()
                );
            }

            let profile_path_cloned = profile_path.clone();
            let skip_ids_cloned = skip_ids.clone();
            let limit = Some(args.limit);
            let timeout = args.timeout;

            let rpc_outcome = tokio::task::spawn_blocking(move || -> Result<_> {
                let display_session = DisplaySession::ensure()?;
                cloud_coding::backfill_threads(
                    service,
                    &profile_path_cloned,
                    limit,
                    &skip_ids_cloned,
                    timeout,
                    &display_session,
                )
            })
            .await
            .context("backfill_threads blocking task join error")?;

            match rpc_outcome {
                Ok(resp) => {
                    let effective_email = resp
                        .account_email
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .or_else(|| metadata_email.clone());

                    if let Some(ref email) = effective_email {
                        persist_profile_metadata_email(profile_path, &provider, email);
                    }

                    let discovered_count = resp.discovered_threads.len();
                    total_discovered += discovered_count;

                    let mut synced_in_batch = 0usize;
                    let now_iso = Utc::now().to_rfc3339();

                    for extracted in &resp.threads {
                        let turns = build_chat_turns(&extracted.turns, &extracted.markdown);
                        if turns.is_empty() {
                            continue;
                        }
                        let title = extracted
                            .title
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("(untitled)")
                            .to_string();

                        let updated_at = extracted
                            .updated_at
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&now_iso)
                            .to_string();

                        let created_at = turns
                            .first()
                            .and_then(|t| t.created_at.clone())
                            .unwrap_or_else(|| updated_at.clone());

                        let mut extra_metadata = BTreeMap::new();
                        extra_metadata.insert("session_kind".to_string(), "chat".to_string());
                        extra_metadata.insert("profile_name".to_string(), profile_name.clone());
                        if let Some(ref email) = effective_email {
                            extra_metadata.insert("account_email".to_string(), email.clone());
                        }

                        let session_id = format!("{}:{}:{}", provider, profile_name, extracted.id);
                        let req = UpsertChatSessionRequest {
                            session_id,
                            provider: provider.clone(),
                            profile_name: profile_name.clone(),
                            provider_conversation_id: Some(extracted.id.clone()),
                            origin: ChatOrigin::Human {
                                surface: ChatSurface::Backfill,
                            },
                            cipher: ChatAeadCipher::Aes256Gcm,
                            created_at,
                            updated_at,
                            payload: ChatConversationPayload {
                                title,
                                provider_url: extracted.url.clone(),
                                model: None,
                                turns,
                                extra_metadata,
                            },
                        };

                        store.upsert_session(&req).await.with_context(|| {
                            format!(
                                "Failed to upsert session {}:{}:{}",
                                provider, profile_name, extracted.id
                            )
                        })?;
                        synced_in_batch += 1;
                    }

                    // Update durable backfill cursor in `chat_backfill_cursors`.
                    let provider_summaries: Vec<ProviderThreadSummary> = resp
                        .discovered_threads
                        .iter()
                        .map(|t| ProviderThreadSummary {
                            id: t.id.clone(),
                            title: t.title.clone().unwrap_or_default(),
                            url: t.url.clone().unwrap_or_default(),
                            updated_at_hint: t.updated_at.clone(),
                        })
                        .collect();
                    let prev_cursor =
                        store.get_backfill_cursor(&provider, profile_name).await.ok().flatten();
                    let plan = BackfillSyncPlanner::plan_sweep(
                        &provider_summaries,
                        prev_cursor.as_ref(),
                        args.limit as usize,
                    );
                    let _ = store
                        .record_backfill_sweep_success(
                            &provider,
                            profile_name,
                            &plan,
                            synced_in_batch as u64,
                            300,
                            Utc::now(),
                        )
                        .await;

                    total_synced += synced_in_batch;
                    let skipped_count = discovered_count.saturating_sub(resp.threads.len());

                    if !args.json {
                        eprintln!(
                            "[chat-history]   -> ok: discovered={} newly_synced={} skipped_existing={}",
                            discovered_count, synced_in_batch, skipped_count
                        );
                    }

                    reports.push(ProfileSweepReport {
                        provider,
                        profile_name: profile_name.clone(),
                        account_email: effective_email,
                        status: "ok".to_string(),
                        discovered_count,
                        synced_count: synced_in_batch,
                        skipped_existing_count: skipped_count,
                        error: None,
                    });
                }
                Err(err) => {
                    let is_auth = cloud_coding::is_authentication_error(&err);
                    let status = if is_auth {
                        "not_authenticated"
                    } else {
                        "error"
                    };
                    let err_msg = format!("{err:#}");
                    let _ = store
                        .record_backfill_failure(&provider, profile_name, &err_msg, Utc::now())
                        .await;

                    if !args.json {
                        eprintln!(
                            "[chat-history]   -> {}: {}",
                            status,
                            err.to_string().lines().next().unwrap_or("failed")
                        );
                    }

                    reports.push(ProfileSweepReport {
                        provider,
                        profile_name: profile_name.clone(),
                        account_email: metadata_email,
                        status: status.to_string(),
                        discovered_count: 0,
                        synced_count: 0,
                        skipped_existing_count: 0,
                        error: Some(err_msg),
                    });

                    if !is_multi_sweep {
                        return Err(err);
                    }
                }
            }
        }
    }

    // Refresh the warm encrypted BM25 FTS snapshot if any sessions were synced.
    let fts_docs = store.save_fts_snapshot("latest").await.unwrap_or(0);

    if args.json {
        let out = serde_json::json!({
            "totalDiscovered": total_discovered,
            "totalSynced": total_synced,
            "ftsSnapshotDocuments": fts_docs,
            "sweeps": reports,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!(
            "Backfill complete: discovered={} newly_synced={} total_indexed_in_fts_snapshot={}",
            total_discovered, total_synced, fts_docs
        );
    }

    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionListItemJson {
    session_id: String,
    session_kind: String,
    provider: String,
    profile_name: String,
    account_email: Option<String>,
    provider_conversation_id: Option<String>,
    origin_kind: String,
    surface: String,
    turn_count: u32,
    uncompressed_bytes: usize,
    compressed_bytes: usize,
    created_at: String,
    updated_at: String,
    title: String,
    preview_snippet: String,
    provider_url: Option<String>,
}

impl SessionListItemJson {
    fn from_decrypted(s: &DecryptedChatSession) -> Self {
        Self {
            session_id: s.session_id.clone(),
            session_kind: s.session_kind().as_str().to_string(),
            provider: s.provider.clone(),
            profile_name: s.profile_name.clone(),
            account_email: s.account_email().map(String::from),
            provider_conversation_id: s.provider_conversation_id.clone(),
            origin_kind: s.origin.origin_kind_str().to_string(),
            surface: s.origin.surface_str().to_string(),
            turn_count: s.turn_count,
            uncompressed_bytes: s.uncompressed_bytes,
            compressed_bytes: s.compressed_bytes,
            created_at: s.created_at.clone(),
            updated_at: s.updated_at.clone(),
            title: s.summary.title.clone(),
            preview_snippet: s.summary.preview_snippet.clone(),
            provider_url: s.payload.provider_url.clone(),
        }
    }
}

#[allow(clippy::disallowed_methods)]
async fn execute_list(args: ChatHistoryListArgs) -> Result<()> {
    let origin_filter = parse_origin_filter(&args.origin)?;
    let kind_filter = SessionKindFilter::parse(&args.kind);
    let provider_filter = args
        .service
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));

    let store = EncryptedChatHistoryStore::open_default_daemon()
        .await
        .context("Failed to open encrypted chat history store")?;

    let sessions = store
        .list_sessions_filtered(
            kind_filter,
            origin_filter,
            provider_filter,
            args.browser_profile.as_deref(),
            args.limit,
        )
        .await
        .context("Failed to list encrypted chat sessions")?;

    if args.json {
        let items: Vec<SessionListItemJson> =
            sessions.iter().map(SessionListItemJson::from_decrypted).collect();
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }

    if sessions.is_empty() {
        println!("No matching chat history sessions found.");
        return Ok(());
    }

    for s in &sessions {
        let email = s.account_email().unwrap_or("-");
        println!(
            "{}\t{}\t{}\t{}\tturns={}\t{}\t{}",
            s.session_id,
            s.provider,
            s.profile_name,
            email,
            s.turn_count,
            s.updated_at,
            s.summary.title
        );
    }

    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchHitJson {
    session_id: String,
    provider: String,
    profile_name: String,
    account_email: Option<String>,
    provider_conversation_id: Option<String>,
    origin_kind: String,
    bm25_score: f64,
    matched_turn_index: Option<u32>,
    updated_at: String,
    title: String,
    snippet: String,
}

#[allow(clippy::disallowed_methods)]
async fn execute_search(args: ChatHistorySearchArgs) -> Result<()> {
    let origin_filter = parse_origin_filter(&args.origin)?;
    let kind_filter = SessionKindFilter::parse(&args.kind);
    let provider = args
        .service
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(String::from);

    let store = EncryptedChatHistoryStore::open_default_daemon()
        .await
        .context("Failed to open encrypted chat history store")?;

    let query = ChatSearchQuery {
        query: args.query.clone(),
        origin_filter,
        provider,
        profile_name: args.browser_profile.clone(),
        limit: args.limit,
    };

    let hits = store
        .search_unified(&query, kind_filter)
        .await
        .context("Encrypted chat history search failed")?;

    if args.json {
        let mut out = Vec::with_capacity(hits.len());
        for h in &hits {
            let email = store
                .get_session(&h.session_id)
                .await
                .ok()
                .flatten()
                .and_then(|s| s.account_email().map(String::from));
            out.push(SearchHitJson {
                session_id: h.session_id.clone(),
                provider: h.provider.clone(),
                profile_name: h.profile_name.clone(),
                account_email: email,
                provider_conversation_id: h.provider_conversation_id.clone(),
                origin_kind: h.origin.origin_kind_str().to_string(),
                bm25_score: h.bm25_score,
                matched_turn_index: h.matched_turn_index,
                updated_at: h.updated_at.clone(),
                title: h.title.clone(),
                snippet: h.snippet.clone(),
            });
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    if hits.is_empty() {
        println!(
            "No matching conversations found for query {:?}.",
            args.query
        );
        return Ok(());
    }

    for h in &hits {
        println!(
            "[{:.2}] {}\t({}/{})\t{}\n  {}",
            h.bm25_score,
            h.session_id,
            h.provider,
            h.profile_name,
            h.title,
            h.snippet.replace('\n', " ")
        );
    }

    Ok(())
}

#[allow(clippy::disallowed_methods)]
async fn execute_show(args: ChatHistoryShowArgs) -> Result<()> {
    let store = EncryptedChatHistoryStore::open_default_daemon()
        .await
        .context("Failed to open encrypted chat history store")?;

    let mut session = store.get_session(&args.session_id).await?;
    if session.is_none() {
        // Also allow looking up by bare `provider_conversation_id` suffix.
        let all = store
            .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 5_000)
            .await?;
        session = all.into_iter().find(|s| {
            s.provider_conversation_id.as_deref() == Some(args.session_id.as_str())
                || s.session_id.ends_with(&format!(":{}", args.session_id))
        });
    }

    let Some(s) = session else {
        anyhow::bail!(
            "Chat session '{}' not found in encrypted store",
            args.session_id
        );
    };

    if args.json {
        let out = serde_json::json!({
            "sessionId": s.session_id,
            "sessionKind": s.session_kind().as_str(),
            "provider": s.provider,
            "profileName": s.profile_name,
            "accountEmail": s.account_email(),
            "providerConversationId": s.provider_conversation_id,
            "origin": s.origin,
            "cipher": s.cipher.as_str(),
            "turnCount": s.turn_count,
            "uncompressedBytes": s.uncompressed_bytes,
            "compressedBytes": s.compressed_bytes,
            "createdAt": s.created_at,
            "updatedAt": s.updated_at,
            "summary": s.summary,
            "payload": s.payload,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    println!("# {}", s.payload.title);
    println!(
        "Session ID: {} | Provider: {} | Profile: {} | Account: {} | Turns: {} | Size: {}B -> {}B (zstd+AEAD)",
        s.session_id,
        s.provider,
        s.profile_name,
        s.account_email().unwrap_or("-"),
        s.turn_count,
        s.uncompressed_bytes,
        s.compressed_bytes
    );
    if let Some(ref url) = s.payload.provider_url {
        println!("URL: {url}");
    }
    println!();

    for turn in &s.payload.turns {
        let role_header = match turn.role {
            ChatRole::User => "## User",
            ChatRole::Assistant => "## Assistant",
            ChatRole::System => "## System",
            ChatRole::Tool => "## Tool",
        };
        println!("{role_header}\n\n{}\n", turn.content);
    }

    Ok(())
}

#[allow(clippy::disallowed_methods)]
async fn execute_status(args: ChatHistoryStatusArgs) -> Result<()> {
    let store = EncryptedChatHistoryStore::open_default_daemon()
        .await
        .context("Failed to open encrypted chat history store")?;

    let all_sessions = store
        .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 10_000)
        .await?;
    let cursors = store.list_backfill_cursors().await?;
    let fts_snapshot = store.load_fts_snapshot("latest").await.ok().flatten();

    let mut total_uncompressed = 0usize;
    let mut total_compressed = 0usize;
    let mut by_provider: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_account: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_profile: BTreeMap<String, usize> = BTreeMap::new();

    for s in &all_sessions {
        total_uncompressed += s.uncompressed_bytes;
        total_compressed += s.compressed_bytes;
        *by_provider.entry(s.provider.clone()).or_insert(0) += 1;
        *by_profile.entry(s.profile_name.clone()).or_insert(0) += 1;
        let acct_key = s
            .account_email()
            .map(String::from)
            .unwrap_or_else(|| format!("profile:{}", s.profile_name));
        *by_account.entry(acct_key).or_insert(0) += 1;
    }

    if args.json {
        let out = serde_json::json!({
            "totalSessions": all_sessions.len(),
            "totalUncompressedBytes": total_uncompressed,
            "totalCompressedEncryptedBytes": total_compressed,
            "byProvider": by_provider,
            "byProfile": by_profile,
            "byAccount": by_account,
            "ftsSnapshotDocuments": fts_snapshot.as_ref().map(|f| f.documents.len()).unwrap_or(0),
            "ftsSnapshotCoveredUpTo": fts_snapshot.as_ref().map(|f| f.covered_up_to_updated_at.clone()),
            "backfillCursors": cursors,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    println!("Encrypted Chat History Status");
    println!("  Total sessions:             {}", all_sessions.len());
    println!("  Uncompressed payload bytes: {}", total_uncompressed);
    println!("  Compressed+AEAD bytes:      {}", total_compressed);
    println!(
        "  FTS snapshot documents:     {}",
        fts_snapshot.as_ref().map(|f| f.documents.len()).unwrap_or(0)
    );
    println!("\nBy Provider:");
    for (prov, count) in &by_provider {
        println!("  {prov:<12} {count}");
    }
    println!("\nBy Account / Profile:");
    for (acct, count) in &by_account {
        println!("  {acct:<42} {count}");
    }
    if !cursors.is_empty() {
        println!("\nBackfill Cursors:");
        for c in &cursors {
            println!(
                "  {:<8} {:<38} synced={:<4} complete={:<5} failures={} {}",
                c.provider,
                c.profile_name,
                c.total_synced_conversations,
                c.backfill_complete,
                c.consecutive_failures,
                c.last_error
                    .as_deref()
                    .map(|e| format!("err={}", e.lines().next().unwrap_or("")))
                    .unwrap_or_default()
            );
        }
    }

    Ok(())
}

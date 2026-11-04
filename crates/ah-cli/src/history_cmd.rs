// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah history`: search and read the history sources through the daemon
//! (Sensitive Data Sources SDS8; `specs/Sensitive-Data-Sources.md`
//! § "Delivery to agents" and § "History conversation model and delivery as
//! implemented (SDS8)"; `specs/CLI/history.md`).
//!
//! - `ah history sources`: the sources this caller may read;
//! - `ah history list`: conversations, most recently active first;
//! - `ah history search <query>`: one search across the sources;
//! - `ah history show <conversation>`: a normalized transcript;
//! - `ah history thread <conversation> --message <id>`: the messages around
//!   one message.
//!
//! Every subcommand prints Markdown by default and the model's JSON with
//! `--format json` (or `--json`). It never opens the history store: inside a
//! session it presents the session's capability token, outside one a
//! connection-bound GUI token ([`client`]). The same operations back the
//! `ah mcp history` tools ([`mcp`]) and, inside a session, the
//! `llm-chat-history` view `ah chat-history list|search|show` becomes
//! ([`chat_history_view`]).

pub mod client;
pub mod mcp;
pub mod render;

use ah_domain_types::conversation::{
    ConversationTranscript, HistoryConversations, HistorySearchResults, HistorySources,
    HistoryThread, LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE,
};
use ah_domain_types::screen_activity::{SCREEN_ACTIVITY_SOURCE, ScreenActivitySearchResults};
use anyhow::{Context as _, Result};
use clap::{Args, Subcommand, ValueEnum};

use client::{HistoryClient, path_segment, query_string};

/// `ah history`.
#[derive(Args, Clone, Debug)]
#[command(
    about = "Search and read the history sources this session or user may read (through the daemon)",
    after_help = r#"EXAMPLES:
    # Which sources can I read?
    ah history sources

    # One search across every readable source
    ah history search "slate heron"

    # Only the web LLM chats of one account, since a date
    ah history search deploy --source llm-chat-history \
        --partition chatgpt:alice@example.com --after 2026-10-01T00:00:00Z

    # A normalized transcript, as Markdown or JSON
    ah history show chatgpt:alice@example.com:c-101
    ah history show chatgpt:alice@example.com:c-101 --format json

    # The messages around one message
    ah history thread chatgpt:alice@example.com:c-101 --message 4 --before 2 --after 2
"#
)]
pub struct HistoryArgs {
    #[command(subcommand)]
    pub command: HistoryCommands,
}

/// Subcommands under `ah history`.
#[derive(Subcommand, Clone, Debug)]
pub enum HistoryCommands {
    /// The history sources you may read, with conversation counts.
    Sources(HistorySourcesArgs),
    /// Conversations, most recently active first.
    List(HistoryListArgs),
    /// Search every readable source at once (words, "phrases", prefix*).
    Search(HistorySearchArgs),
    /// Print one conversation as a normalized transcript.
    Show(HistoryShowArgs),
    /// Print the messages around one message of a conversation.
    Thread(HistoryThreadArgs),
    /// Sync the configured history accounts ([history-accounts.<name>]):
    /// the daemon reads Slack, e-mail, GitHub and the exports into the
    /// messages, email and forums sources. Outside a session only.
    Sync(HistorySyncArgs),
    /// Read one page of the Apple Messages store, as JSON. The daemon runs
    /// this in a helper process so that it never opens that foreign
    /// database itself.
    #[command(name = "read-apple-messages", hide = true)]
    ReadAppleMessages(ReadAppleMessagesArgs),
}

/// `ah history sync`.
#[derive(Args, Clone, Debug)]
pub struct HistorySyncArgs {
    /// Only this configured account; repeatable. Every account by default.
    #[arg(long = "account", value_name = "NAME")]
    pub accounts: Vec<String>,
    #[command(flatten)]
    pub output: HistoryOutputArgs,
}

/// `ah history read-apple-messages` (the daemon's helper).
#[derive(Args, Clone, Debug)]
pub struct ReadAppleMessagesArgs {
    /// The store (`chat.db`).
    #[arg(long)]
    pub path: std::path::PathBuf,
    /// Read the messages after this `ROWID`.
    #[arg(long, default_value_t = 0)]
    pub after: i64,
    /// Rows to read at most.
    #[arg(long, default_value_t = ah_history_adapters::apple_messages::MESSAGES_PER_PAGE)]
    pub limit: usize,
}

/// How a subcommand prints its result.
#[derive(ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryFormat {
    /// A Markdown document.
    #[default]
    Markdown,
    /// The model's JSON.
    Json,
}

/// Output options every subcommand takes.
#[derive(Args, Clone, Debug, Default)]
pub struct HistoryOutputArgs {
    /// Output format.
    #[arg(long, value_enum, default_value_t = HistoryFormat::Markdown)]
    pub format: HistoryFormat,
    /// Shorthand for `--format json`.
    #[arg(long)]
    pub json: bool,
}

impl HistoryOutputArgs {
    fn format(&self, global_json: bool) -> HistoryFormat {
        if self.json || global_json {
            HistoryFormat::Json
        } else {
            self.format
        }
    }
}

/// The filters of the reads that list or search.
#[derive(Args, Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryFilterArgs {
    /// Only this source (`llm-chat-history`, `session-history`); repeatable.
    #[arg(long = "source", value_name = "SOURCE")]
    pub sources: Vec<String>,
    /// Only this account partition (`<platform>:<account>`).
    #[arg(long, value_name = "PARTITION")]
    pub partition: Option<String>,
    /// Only conversations with a participant containing this text.
    #[arg(long, value_name = "NAME")]
    pub participant: Option<String>,
    /// Only this platform (`chatgpt`, `claude`, an agent's name).
    #[arg(long, value_name = "PLATFORM")]
    pub platform: Option<String>,
    /// Only conversations active at or after this RFC 3339 instant.
    #[arg(long, value_name = "INSTANT")]
    pub after: Option<String>,
    /// Only conversations begun at or before this RFC 3339 instant.
    #[arg(long, value_name = "INSTANT")]
    pub before: Option<String>,
}

impl HistoryFilterArgs {
    fn source_param(&self) -> Option<String> {
        let sources: Vec<&str> =
            self.sources.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        (!sources.is_empty()).then(|| sources.join(","))
    }

    fn pairs(&self) -> Vec<(&'static str, Option<String>)> {
        vec![
            ("source", self.source_param()),
            ("partition", self.partition.clone()),
            ("participant", self.participant.clone()),
            ("platform", self.platform.clone()),
            ("after", self.after.clone()),
            ("before", self.before.clone()),
        ]
    }
}

/// `ah history sources`.
#[derive(Args, Clone, Debug, Default)]
pub struct HistorySourcesArgs {
    #[command(flatten)]
    pub filter: HistoryFilterArgs,
    #[command(flatten)]
    pub output: HistoryOutputArgs,
}

/// `ah history list`.
#[derive(Args, Clone, Debug, Default)]
pub struct HistoryListArgs {
    #[command(flatten)]
    pub filter: HistoryFilterArgs,
    /// At most this many conversations (1-200).
    #[arg(long, default_value_t = 50, value_name = "N")]
    pub limit: usize,
    #[command(flatten)]
    pub output: HistoryOutputArgs,
}

/// `ah history search`.
#[derive(Args, Clone, Debug, Default)]
pub struct HistorySearchArgs {
    /// The query: words (all must match), "quoted phrases" and prefix*
    /// words; anything else is literal text.
    #[arg(value_name = "QUERY")]
    pub query: String,
    #[command(flatten)]
    pub filter: HistoryFilterArgs,
    /// At most this many hits (1-100).
    #[arg(long, default_value_t = 20, value_name = "N")]
    pub limit: usize,
    #[command(flatten)]
    pub screen: ScreenActivityFilterArgs,
    #[command(flatten)]
    pub output: HistoryOutputArgs,
}

/// Filters that apply only to a `--source screen-activity` search (SDS17):
/// the archive records screen states, so they narrow by application, window,
/// URL, session and trust mode rather than by participant or platform.
#[derive(Args, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScreenActivityFilterArgs {
    /// (screen-activity) The trust mode to search: `personal` (default),
    /// `agent-session` or `org-monitored`.
    #[arg(long, value_name = "MODE")]
    pub mode: Option<String>,
    /// (screen-activity) Only entries whose application contains this text.
    #[arg(long, value_name = "APP")]
    pub app: Option<String>,
    /// (screen-activity) Only entries whose window title contains this text.
    #[arg(long, value_name = "WINDOW")]
    pub window: Option<String>,
    /// (screen-activity) Only entries whose URL contains this text.
    #[arg(long = "entry-url", value_name = "URL")]
    pub url: Option<String>,
    /// (screen-activity) Only entries of this agent session.
    #[arg(long, value_name = "SESSION")]
    pub session: Option<String>,
    /// (screen-activity) Ask for keyframe images; they are returned only when
    /// the grant allows them.
    #[arg(long)]
    pub images: bool,
}

/// Whether `sources` names the screen-activity source and nothing else.
pub fn is_screen_activity(sources: &[String]) -> bool {
    let named: Vec<&str> = sources.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    named == [SCREEN_ACTIVITY_SOURCE]
}

/// `ah history show`.
#[derive(Args, Clone, Debug, Default)]
pub struct HistoryShowArgs {
    /// The conversation's id (as `search` and `list` print it).
    #[arg(value_name = "CONVERSATION")]
    pub conversation: String,
    /// Read it only from this source; repeatable.
    #[arg(long = "source", value_name = "SOURCE")]
    pub sources: Vec<String>,
    #[command(flatten)]
    pub output: HistoryOutputArgs,
}

/// `ah history thread`.
#[derive(Args, Clone, Debug, Default)]
pub struct HistoryThreadArgs {
    /// The conversation's id.
    #[arg(value_name = "CONVERSATION")]
    pub conversation: String,
    /// The message to show the thread around (its id, as `show` prints it).
    #[arg(long, value_name = "ID")]
    pub message: String,
    /// Messages before it (at most 50; default 5).
    #[arg(long, value_name = "N")]
    pub before: Option<u32>,
    /// Messages after it (at most 50; default 5).
    #[arg(long, value_name = "N")]
    pub after: Option<u32>,
    /// Read it only from this source; repeatable.
    #[arg(long = "source", value_name = "SOURCE")]
    pub sources: Vec<String>,
    #[command(flatten)]
    pub output: HistoryOutputArgs,
}

/// The history operations over a [`HistoryClient`], shared by the CLI and
/// the MCP server.
#[derive(Debug)]
pub struct HistoryOps {
    client: HistoryClient,
}

fn decode<T: serde::de::DeserializeOwned>(value: serde_json::Value, what: &str) -> Result<T> {
    serde_json::from_value(value).with_context(|| format!("the daemon's {what} response"))
}

fn sources_param(sources: &[String]) -> Option<String> {
    let sources: Vec<&str> = sources.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    (!sources.is_empty()).then(|| sources.join(","))
}

impl HistoryOps {
    /// Operations over `client`.
    pub fn new(client: HistoryClient) -> Self {
        Self { client }
    }

    /// Connect as [`HistoryClient::connect`] does.
    pub async fn connect() -> Result<Self> {
        Ok(Self::new(HistoryClient::connect().await?))
    }

    /// The sources this caller may read.
    pub async fn sources(&self, filter: &HistoryFilterArgs) -> Result<HistorySources> {
        let query = query_string(&filter.pairs());
        decode(
            self.client.get(&format!("api/v1/history/sources?{query}")).await?,
            "sources",
        )
    }

    /// Conversations, most recently active first.
    pub async fn list(
        &self,
        filter: &HistoryFilterArgs,
        limit: usize,
    ) -> Result<HistoryConversations> {
        let mut pairs = filter.pairs();
        pairs.push(("limit", Some(limit.to_string())));
        let query = query_string(&pairs);
        decode(
            self.client.get(&format!("api/v1/history/conversations?{query}")).await?,
            "conversations",
        )
    }

    /// One search across the sources.
    pub async fn search(
        &self,
        query: &str,
        filter: &HistoryFilterArgs,
        limit: usize,
    ) -> Result<HistorySearchResults> {
        let mut pairs = vec![("q", Some(query.to_string()))];
        pairs.extend(filter.pairs());
        pairs.push(("limit", Some(limit.to_string())));
        let query = query_string(&pairs);
        decode(
            self.client.get(&format!("api/v1/history/search?{query}")).await?,
            "search",
        )
    }

    /// Search the screen-activity archive (SDS17): entries filtered by text,
    /// application, window, URL, session, trust mode and time. Masking,
    /// budgets and audit apply exactly as for a history search, and images are
    /// returned only when the grant allows them.
    pub async fn screen_activity_search(
        &self,
        query: &str,
        filter: &HistoryFilterArgs,
        screen: &ScreenActivityFilterArgs,
        limit: usize,
    ) -> Result<ScreenActivitySearchResults> {
        let pairs: Vec<(&str, Option<String>)> = vec![
            ("q", Some(query.to_string())),
            ("mode", screen.mode.clone()),
            ("app", screen.app.clone()),
            ("window", screen.window.clone()),
            ("url", screen.url.clone()),
            ("session", screen.session.clone()),
            ("after", filter.after.clone()),
            ("before", filter.before.clone()),
            ("images", screen.images.then(|| "true".to_string())),
            ("limit", Some(limit.to_string())),
        ];
        let query_string = query_string(&pairs);
        decode(
            self.client
                .get(&format!(
                    "api/v1/history/screen-activity/search?{query_string}"
                ))
                .await?,
            "screen-activity search",
        )
    }

    /// One conversation.
    pub async fn show(
        &self,
        conversation: &str,
        sources: &[String],
    ) -> Result<ConversationTranscript> {
        let query = query_string(&[("source", sources_param(sources))]);
        decode(
            self.client
                .get(&format!(
                    "api/v1/history/conversations/{}?{query}",
                    path_segment(conversation)
                ))
                .await?,
            "conversation",
        )
    }

    /// The messages around `message` in `conversation`.
    pub async fn thread(
        &self,
        conversation: &str,
        message: &str,
        before: Option<u32>,
        after: Option<u32>,
        sources: &[String],
    ) -> Result<HistoryThread> {
        let query = query_string(&[
            ("message", Some(message.to_string())),
            ("before", before.map(|n| n.to_string())),
            ("after", after.map(|n| n.to_string())),
            ("source", sources_param(sources)),
        ]);
        decode(
            self.client
                .get(&format!(
                    "api/v1/history/conversations/{}/thread?{query}",
                    path_segment(conversation)
                ))
                .await?,
            "thread",
        )
    }
}

/// The daemon's answer to `ah history sync`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySyncReports {
    /// One report per account.
    pub accounts: Vec<ah_history_adapters::SyncReport>,
}

impl HistoryOps {
    /// Sync `accounts` (every configured account when empty), outside a
    /// session.
    pub async fn sync(&self, accounts: &[String]) -> Result<HistorySyncReports> {
        decode(
            self.client
                .post(
                    "api/v1/history/sync",
                    &serde_json::json!({ "accounts": accounts }),
                )
                .await?,
            "sync",
        )
    }
}

/// Print `value` as `format` asks: its JSON, or `markdown(value)`.
fn emit<T: serde::Serialize>(
    out: &mut impl std::io::Write,
    format: HistoryFormat,
    value: &T,
    markdown: impl FnOnce(&T) -> String,
) -> Result<()> {
    match format {
        HistoryFormat::Json => writeln!(out, "{}", serde_json::to_string_pretty(value)?)?,
        HistoryFormat::Markdown => write!(out, "{}", markdown(value))?,
    }
    Ok(())
}

impl HistoryArgs {
    /// Run the subcommand, printing to stdout.
    pub async fn run(self, global_json: bool) -> Result<()> {
        if let HistoryCommands::ReadAppleMessages(args) = &self.command {
            // The helper reads a local file and talks to no daemon.
            return read_apple_messages(args, &mut std::io::stdout());
        }
        if matches!(self.command, HistoryCommands::Sync(_))
            && HistoryClient::session_only()?.is_some()
        {
            anyhow::bail!(
                "ah history sync runs outside a session only: syncing makes the daemon sign in \
                 to your accounts, which is yours to start"
            );
        }
        let ops = HistoryOps::connect().await?;
        self.run_with(&ops, global_json, &mut std::io::stdout()).await
    }

    /// Run the subcommand over `ops`, printing to `out`.
    pub async fn run_with(
        self,
        ops: &HistoryOps,
        global_json: bool,
        out: &mut impl std::io::Write,
    ) -> Result<()> {
        match self.command {
            HistoryCommands::Sources(args) => {
                let sources = ops.sources(&args.filter).await?;
                emit(
                    out,
                    args.output.format(global_json),
                    &sources,
                    render::sources,
                )
            }
            HistoryCommands::List(args) => {
                let conversations = ops.list(&args.filter, args.limit).await?;
                emit(
                    out,
                    args.output.format(global_json),
                    &conversations,
                    render::conversations,
                )
            }
            HistoryCommands::Search(args) => {
                // A screen-activity search returns entries, not conversations,
                // so it has its own endpoint and renderer (SDS17).
                if is_screen_activity(&args.filter.sources) {
                    let results = ops
                        .screen_activity_search(&args.query, &args.filter, &args.screen, args.limit)
                        .await?;
                    emit(
                        out,
                        args.output.format(global_json),
                        &results,
                        render::screen_activity,
                    )
                } else {
                    let results = ops.search(&args.query, &args.filter, args.limit).await?;
                    emit(
                        out,
                        args.output.format(global_json),
                        &results,
                        render::search,
                    )
                }
            }
            HistoryCommands::Show(args) => {
                let transcript = ops.show(&args.conversation, &args.sources).await?;
                emit(
                    out,
                    args.output.format(global_json),
                    &transcript,
                    render::transcript,
                )
            }
            HistoryCommands::Thread(args) => {
                let thread = ops
                    .thread(
                        &args.conversation,
                        &args.message,
                        args.before,
                        args.after,
                        &args.sources,
                    )
                    .await?;
                emit(
                    out,
                    args.output.format(global_json),
                    &thread,
                    render::thread,
                )
            }
            HistoryCommands::Sync(args) => {
                let reports = ops.sync(&args.accounts).await?;
                emit(out, args.output.format(global_json), &reports, render::sync)
            }
            HistoryCommands::ReadAppleMessages(args) => read_apple_messages(&args, out),
        }
    }
}

/// `ah history read-apple-messages`: one page of the store, as JSON
/// (`ah_history_adapters::apple_messages::read_store_page`).
fn read_apple_messages(args: &ReadAppleMessagesArgs, out: &mut impl std::io::Write) -> Result<()> {
    let page =
        ah_history_adapters::apple_messages::read_store_page(&args.path, args.after, args.limit)?;
    serde_json::to_writer(&mut *out, &page)?;
    writeln!(out)?;
    Ok(())
}

// =============================================================================
// `ah chat-history` as the llm-chat-history view of `ah history`
// =============================================================================

/// A direct-read `ah chat-history` command, as the history view runs it
/// inside a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatHistoryView {
    /// `ah chat-history list`.
    List {
        kind: String,
        service: Option<String>,
        browser_profile: Option<String>,
        limit: usize,
    },
    /// `ah chat-history search`.
    Search {
        query: String,
        kind: String,
        service: Option<String>,
        browser_profile: Option<String>,
        limit: usize,
    },
    /// `ah chat-history show`.
    Show { session_id: String },
}

/// The history filter of a `--kind` / `--service` / `--browser-profile`
/// selection: `chat` is the `llm-chat-history` source, `coding` the
/// `session-history` source, `all` whatever the caller may read.
pub fn chat_history_filter(
    kind: &str,
    service: Option<&str>,
    browser_profile: Option<&str>,
) -> HistoryFilterArgs {
    let sources = match ah_local_db::SessionKindFilter::parse(kind) {
        ah_local_db::SessionKindFilter::Chat => vec![LLM_CHAT_HISTORY_SOURCE.to_string()],
        ah_local_db::SessionKindFilter::Coding => vec![SESSION_HISTORY_SOURCE.to_string()],
        ah_local_db::SessionKindFilter::All => Vec::new(),
    };
    let platform = service
        .map(str::trim)
        .filter(|s| {
            !s.is_empty() && !s.eq_ignore_ascii_case("all") && !s.eq_ignore_ascii_case("coding")
        })
        .map(str::to_string);
    HistoryFilterArgs {
        sources,
        participant: browser_profile.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        platform,
        ..HistoryFilterArgs::default()
    }
}

impl ChatHistoryView {
    /// The `ah history` command this view runs.
    pub fn history_command(&self, json: bool) -> HistoryArgs {
        let output = HistoryOutputArgs {
            format: if json {
                HistoryFormat::Json
            } else {
                HistoryFormat::Markdown
            },
            json,
        };
        let command = match self.clone() {
            Self::List {
                kind,
                service,
                browser_profile,
                limit,
            } => HistoryCommands::List(HistoryListArgs {
                filter: chat_history_filter(&kind, service.as_deref(), browser_profile.as_deref()),
                limit,
                output,
            }),
            Self::Search {
                query,
                kind,
                service,
                browser_profile,
                limit,
            } => HistoryCommands::Search(HistorySearchArgs {
                query,
                filter: chat_history_filter(&kind, service.as_deref(), browser_profile.as_deref()),
                limit,
                screen: ScreenActivityFilterArgs::default(),
                output,
            }),
            Self::Show { session_id } => HistoryCommands::Show(HistoryShowArgs {
                conversation: session_id,
                sources: Vec::new(),
                output,
            }),
        };
        HistoryArgs { command }
    }
}

/// Run `view` through the daemon with the session's token, when this
/// process runs inside a session; `Ok(false)` outside one (the caller then
/// reads the store directly, as before SDS8).
///
/// Inside a session the store's files are hidden from the agent anyway
/// (SDS1), so the direct read could only fail; going through the daemon
/// applies the session's grant, governance, budget, masking and audit.
pub async fn chat_history_view(view: ChatHistoryView, json: bool) -> Result<bool> {
    let Some(client) = HistoryClient::session_only()? else {
        return Ok(false);
    };
    view.history_command(json)
        .run_with(&HistoryOps::new(client), json, &mut std::io::stdout())
        .await?;
    Ok(true)
}

#[cfg(test)]
mod tests;

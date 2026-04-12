// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Telegram bridge for driving Manager Agent flows through the local REST API.

#![allow(clippy::disallowed_methods)] // CLI bridge intentionally prints operator status.

use ah_core::{
    AgentCatalogProvider, LocalAgentCatalog, LocalAgentCatalogConfig,
    channel_registry::ChannelRegistry,
    communication::{
        ChannelMessage, CommunicationChannel, ConversationContext, InboundMessage, MessageId,
        Urgency,
    },
    telegram_channel::TelegramChannel,
};
use ah_domain_types::{
    AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild, ExperimentalFeature,
};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, FeedbackFilterQuery, FeedbackResponse, FeedbackType,
    OutputConfig, RepoConfig, RepoMode, RespondToFeedbackRequest, RuntimeConfig, RuntimeType,
    SessionPromptRequest, SessionPromptResponse, TaskExecutorRequest, TaskSessionInfo,
    TaskSessionsResponse,
};
use ah_rest_client::{AuthConfig, RestClient};
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::MissedTickBehavior;

const DEFAULT_SERVER_PORT: u16 = 9080;
const DEFAULT_POLL_INTERVAL_SECS: u64 = 3;
const STARTUP_HISTORY_GRACE_SECS: u64 = 5;
const MANAGER_BRIDGE_STATE_FILENAME: &str = ".ah/manager-bridge-state.json";
const MANAGER_BRIDGE_STATE_VERSION: u32 = 1;

#[derive(Args, Clone, Debug)]
pub struct ListenArgs {
    /// Agent Harbor REST server base URL
    #[arg(long, default_value_t = default_server_url())]
    pub server: String,

    /// Poll interval for task feedback and completion updates
    #[arg(long, default_value_t = DEFAULT_POLL_INTERVAL_SECS)]
    pub poll_interval_secs: u64,

    /// API key for authenticated REST servers
    #[arg(long, conflicts_with = "bearer_token")]
    pub api_key: Option<String>,

    /// Bearer token for authenticated REST servers
    #[arg(long, conflicts_with = "api_key")]
    pub bearer_token: Option<String>,

    /// Tenant ID to attach to REST requests
    #[arg(long)]
    pub tenant_id: Option<String>,

    /// Preferred ACP-capable agent when auto-discovering the worker command
    #[arg(long, value_enum)]
    pub agent: Option<AgentSoftware>,

    /// Preferred model when auto-discovering the worker command
    #[arg(long)]
    pub model: Option<String>,

    /// Explicit ACP launch command for the worker agent
    #[arg(long)]
    pub acp_agent_cmd: Option<String>,
}

fn default_server_url() -> String {
    let port = std::env::var("AH_SERVER_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(DEFAULT_SERVER_PORT);
    format!("http://127.0.0.1:{port}")
}

#[async_trait]
trait ManagerBridgeApi: Send + Sync {
    async fn create_task(&self, request: &CreateTaskRequest) -> Result<CreateTaskResponse>;
    async fn get_task_sessions(&self, task_id: &str) -> Result<TaskSessionsResponse>;
    async fn list_pending_feedback(&self, task_id: &str) -> Result<Vec<FeedbackResponse>>;
    async fn respond_to_feedback(
        &self,
        task_id: &str,
        feedback_id: &str,
        request: &RespondToFeedbackRequest,
    ) -> Result<()>;
    async fn prompt_session(
        &self,
        session_id: &str,
        request: &SessionPromptRequest,
    ) -> Result<SessionPromptResponse>;
}

#[derive(Clone)]
struct RestManagerBridgeApi {
    client: RestClient,
}

#[async_trait]
impl ManagerBridgeApi for RestManagerBridgeApi {
    async fn create_task(&self, request: &CreateTaskRequest) -> Result<CreateTaskResponse> {
        self.client.create_task(request).await.map_err(anyhow::Error::new)
    }

    async fn get_task_sessions(&self, task_id: &str) -> Result<TaskSessionsResponse> {
        self.client.get_task_sessions(task_id).await.map_err(anyhow::Error::new)
    }

    async fn list_pending_feedback(&self, task_id: &str) -> Result<Vec<FeedbackResponse>> {
        let response = self
            .client
            .list_feedback_for_task(
                task_id,
                Some(&FeedbackFilterQuery {
                    status: Some("pending".to_string()),
                    feedback_type: None,
                    session_id: None,
                    limit: None,
                    offset: None,
                }),
            )
            .await
            .map_err(anyhow::Error::new)?;
        let mut items = response.items;
        items.reverse();
        Ok(items)
    }

    async fn respond_to_feedback(
        &self,
        task_id: &str,
        feedback_id: &str,
        request: &RespondToFeedbackRequest,
    ) -> Result<()> {
        self.client
            .respond_to_feedback(task_id, feedback_id, request)
            .await
            .map(|_| ())
            .map_err(anyhow::Error::new)
    }

    async fn prompt_session(
        &self,
        session_id: &str,
        request: &SessionPromptRequest,
    ) -> Result<SessionPromptResponse> {
        self.client
            .prompt_session(session_id, request)
            .await
            .map_err(anyhow::Error::new)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ActiveTaskState {
    task_id: String,
    last_thread_id: Option<String>,
    notified_feedback_ids: HashSet<String>,
}

impl ActiveTaskState {
    fn new(task_id: String, last_thread_id: Option<String>) -> Self {
        Self {
            task_id,
            last_thread_id,
            notified_feedback_ids: HashSet::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManagerBridgeStateFile {
    version: u32,
    active_tasks: HashMap<String, ActiveTaskState>,
}

struct TelegramManagerBridge<A> {
    api: A,
    workspace_root: PathBuf,
    configured_chat_id: String,
    startup_cutoff: u64,
    agent_choice: AgentChoice,
    state_path: Option<PathBuf>,
    active_tasks: HashMap<String, ActiveTaskState>,
}

impl<A: ManagerBridgeApi> TelegramManagerBridge<A> {
    #[cfg(test)]
    fn new(
        api: A,
        workspace_root: PathBuf,
        configured_chat_id: String,
        startup_cutoff: u64,
        agent_choice: AgentChoice,
    ) -> Self {
        Self::new_with_state(
            api,
            workspace_root,
            configured_chat_id,
            startup_cutoff,
            agent_choice,
            None,
            HashMap::new(),
        )
    }

    fn load(
        api: A,
        workspace_root: PathBuf,
        configured_chat_id: String,
        startup_cutoff: u64,
        agent_choice: AgentChoice,
    ) -> Result<Self> {
        let state_path = manager_bridge_state_path(&workspace_root);
        let active_tasks = load_bridge_state(&state_path)?;
        Ok(Self::new_with_state(
            api,
            workspace_root,
            configured_chat_id,
            startup_cutoff,
            agent_choice,
            Some(state_path),
            active_tasks,
        ))
    }

    fn new_with_state(
        api: A,
        workspace_root: PathBuf,
        configured_chat_id: String,
        startup_cutoff: u64,
        agent_choice: AgentChoice,
        state_path: Option<PathBuf>,
        active_tasks: HashMap<String, ActiveTaskState>,
    ) -> Self {
        Self {
            api,
            workspace_root,
            configured_chat_id,
            startup_cutoff,
            agent_choice,
            state_path,
            active_tasks,
        }
    }

    fn persist_state(&self) -> Result<()> {
        if let Some(path) = &self.state_path {
            save_bridge_state(path, &self.active_tasks)?;
        }
        Ok(())
    }

    async fn handle_inbound_message(&mut self, msg: InboundMessage) -> Result<Vec<ChannelMessage>> {
        let Some(conversation) = msg.conversation.clone() else {
            return Ok(Vec::new());
        };
        if self.should_ignore_message(&msg, &conversation) {
            return Ok(Vec::new());
        }

        let chat_id = conversation.conversation_id.clone();
        let trimmed = msg.content.trim();
        if trimmed.is_empty() {
            return Ok(vec![bridge_message(
                "Empty messages are ignored. Send a task or answer the pending feedback request."
                    .to_string(),
                Some("Telegram bridge".to_string()),
                Urgency::Low,
                Some("manager_notice".to_string()),
                Some(conversation),
            )]);
        }

        if let Some(task_id) = self.active_tasks.get(&chat_id).map(|state| state.task_id.clone()) {
            let pending_feedback = self.api.list_pending_feedback(&task_id).await?;
            if let Some(feedback) = pending_feedback.first() {
                let response = parse_feedback_response(feedback, trimmed)?;
                self.api
                    .respond_to_feedback(
                        &task_id,
                        &feedback.id,
                        &RespondToFeedbackRequest { response },
                    )
                    .await?;
                if let Some(state) = self.active_tasks.get_mut(&chat_id) {
                    state.notified_feedback_ids.insert(feedback.id.clone());
                    state.last_thread_id = conversation.thread_id.clone();
                }
                self.persist_state()?;
                return Ok(vec![bridge_message(
                    format!(
                        "Recorded your answer for feedback {} on task {}.",
                        feedback.id, task_id
                    ),
                    Some("Feedback recorded".to_string()),
                    Urgency::Normal,
                    Some("feedback_response".to_string()),
                    Some(conversation),
                )]);
            }

            let sessions = self.api.get_task_sessions(&task_id).await?;
            if is_status_query(trimmed) {
                if let Some(state) = self.active_tasks.get_mut(&chat_id) {
                    state.last_thread_id = conversation.thread_id.clone();
                }
                let is_terminal = summarize_terminal_status(&sessions.sessions).is_some();
                if is_terminal {
                    self.active_tasks.remove(&chat_id);
                }
                self.persist_state()?;
                return Ok(vec![current_task_status_message(
                    &task_id,
                    &chat_id,
                    conversation.thread_id.clone(),
                    &sessions,
                )]);
            }

            if let Some(session_id) = pick_promptable_session_id(&sessions) {
                let response = self
                    .api
                    .prompt_session(
                        &session_id,
                        &SessionPromptRequest {
                            prompt: trimmed.to_string(),
                        },
                    )
                    .await?;
                if let Some(state) = self.active_tasks.get_mut(&chat_id) {
                    state.last_thread_id = conversation.thread_id.clone();
                }
                self.persist_state()?;

                let content = if response.accepted {
                    format!("Sent your message to task {}.", task_id)
                } else {
                    format!(
                        "Could not deliver your message to task {}: {}.",
                        task_id,
                        response
                            .stop_reason
                            .unwrap_or_else(|| "the session rejected the prompt".to_string())
                    )
                };

                return Ok(vec![bridge_message(
                    content,
                    Some("Message routed".to_string()),
                    Urgency::Low,
                    Some("task_prompt".to_string()),
                    Some(conversation),
                )]);
            }

            let is_terminal = summarize_terminal_status(&sessions.sessions).is_some();
            if let Some(state) = self.active_tasks.get_mut(&chat_id) {
                state.last_thread_id = conversation.thread_id.clone();
            }
            if is_terminal {
                self.active_tasks.remove(&chat_id);
            }
            self.persist_state()?;
            return Ok(vec![current_task_status_message(
                &task_id,
                &chat_id,
                conversation.thread_id.clone(),
                &sessions,
            )]);
        }

        let response = self.api.create_task(&self.build_task_request(trimmed)).await?;
        self.active_tasks.insert(
            chat_id,
            ActiveTaskState::new(response.task_id.clone(), conversation.thread_id.clone()),
        );
        self.persist_state()?;

        Ok(vec![bridge_message(
            format!(
                "Created task {} from your Telegram message. I’ll send feedback requests and completion updates here.",
                response.task_id
            ),
            Some("Task created".to_string()),
            Urgency::Normal,
            Some("task_created".to_string()),
            Some(conversation),
        )])
    }

    async fn poll_updates(&mut self) -> Result<Vec<ChannelMessage>> {
        let mut outbound = Vec::new();
        let mut finished_chats = Vec::new();
        let mut state_changed = false;

        for chat_id in self.active_tasks.keys().cloned().collect::<Vec<_>>() {
            let Some(snapshot) = self.active_tasks.get(&chat_id).cloned() else {
                continue;
            };

            let pending_feedback = self.api.list_pending_feedback(&snapshot.task_id).await?;
            let new_feedback = pending_feedback
                .iter()
                .filter(|feedback| !snapshot.notified_feedback_ids.contains(&feedback.id))
                .cloned()
                .collect::<Vec<_>>();

            if let Some(state) = self.active_tasks.get_mut(&chat_id) {
                for feedback in &new_feedback {
                    state.notified_feedback_ids.insert(feedback.id.clone());
                }
                state_changed |= !new_feedback.is_empty();
            }

            for feedback in new_feedback {
                outbound.push(format_feedback_prompt(
                    &snapshot.task_id,
                    &chat_id,
                    &snapshot,
                    &feedback,
                ));
            }

            if !pending_feedback.is_empty() {
                continue;
            }

            let sessions = self.api.get_task_sessions(&snapshot.task_id).await?;
            if let Some(message) =
                terminal_status_message(&snapshot.task_id, &chat_id, &snapshot, &sessions)
            {
                outbound.push(message);
                finished_chats.push(chat_id);
                state_changed = true;
            }
        }

        for chat_id in finished_chats {
            self.active_tasks.remove(&chat_id);
        }
        if state_changed {
            self.persist_state()?;
        }

        Ok(outbound)
    }

    fn build_task_request(&self, prompt: &str) -> CreateTaskRequest {
        let mut labels = HashMap::new();
        labels.insert("source".to_string(), "telegram".to_string());

        CreateTaskRequest {
            tenant_id: None,
            project_id: None,
            prompt: prompt.to_string(),
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: Some(self.workspace_root.display().to_string()),
            working_copy_mode: Some("in_place".to_string()),
            sandbox: None,
            agents: vec![self.agent_choice.clone()],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: Some(TaskExecutorRequest::agent_harbor()),
            labels,
            webhooks: Vec::new(),
            fleet: None,
            from_snapshot: None,
            with_desktop: None,
            allow_desktop_sharing: false,
        }
    }

    fn should_ignore_message(
        &self,
        msg: &InboundMessage,
        conversation: &ConversationContext,
    ) -> bool {
        if conversation.channel_type != "telegram" {
            return true;
        }
        if conversation.conversation_id != self.configured_chat_id {
            return true;
        }
        msg.timestamp.saturating_add(STARTUP_HISTORY_GRACE_SECS) < self.startup_cutoff
    }
}

pub async fn run(args: &ListenArgs, workspace_root: &Path) -> Result<()> {
    let registry = ChannelRegistry::load(workspace_root);
    let registration = registry.channels.get("telegram").ok_or_else(|| {
        anyhow!("No Telegram channel is registered. Use `ah manager join telegram ...` first.")
    })?;
    let configured_chat_id = registration
        .config
        .get("chat_id")
        .cloned()
        .ok_or_else(|| anyhow!("Telegram registration is missing chat_id."))?;

    let channel = TelegramChannel::from_config(&registration.config)
        .map_err(|err| anyhow!("Invalid Telegram channel config: {err}"))?;
    channel.enable_inbound();
    let mut inbound = channel
        .subscribe()
        .ok_or_else(|| anyhow!("Telegram inbound polling is not available."))?;

    let workspace_root = std::fs::canonicalize(workspace_root).with_context(|| {
        format!(
            "Failed to canonicalize workspace root {}",
            workspace_root.display()
        )
    })?;
    let auth = build_auth_config(args);
    let client = RestClient::from_url(&args.server, auth)
        .map_err(anyhow::Error::new)
        .with_context(|| format!("Invalid REST server URL {}", args.server))?;
    let agent_choice = resolve_agent_choice(args).await?;
    let startup_cutoff = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut bridge = TelegramManagerBridge::load(
        RestManagerBridgeApi { client },
        workspace_root,
        configured_chat_id.clone(),
        startup_cutoff,
        agent_choice,
    )?;

    println!(
        "Listening for Telegram messages on chat {} and bridging them to {}.",
        configured_chat_id, args.server
    );

    let mut ticker = tokio::time::interval(Duration::from_secs(args.poll_interval_secs.max(1)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticker.tick().await;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("Stopping Telegram manager bridge.");
                break;
            }
            maybe_msg = inbound.recv() => {
                let Some(msg) = maybe_msg else {
                    bail!("Telegram inbound polling stopped unexpectedly.");
                };
                match bridge.handle_inbound_message(msg.clone()).await {
                    Ok(messages) => deliver_messages(&channel, messages)
                        .with_context(|| "Failed to deliver Telegram response")?,
                    Err(err) => deliver_messages(&channel, vec![bridge_message(
                        format!("Telegram bridge error: {err:#}"),
                        Some("Bridge error".to_string()),
                        Urgency::High,
                        Some("manager_error".to_string()),
                        msg.conversation.clone(),
                    )])
                    .with_context(|| "Failed to deliver Telegram error response")?,
                }
            }
            _ = ticker.tick() => {
                match bridge.poll_updates().await {
                    Ok(messages) => {
                        deliver_messages(&channel, messages)
                            .with_context(|| "Failed to deliver Telegram task updates")?;
                    }
                    Err(err) => {
                        eprintln!("Telegram bridge polling error: {err:#}");
                    }
                }
            }
        }
    }

    Ok(())
}

fn manager_bridge_state_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(MANAGER_BRIDGE_STATE_FILENAME)
}

fn load_bridge_state(path: &Path) -> Result<HashMap<String, ActiveTaskState>> {
    if !path.exists() {
        return Ok(HashMap::new());
    }

    let raw = std::fs::read_to_string(path).with_context(|| {
        format!(
            "Failed to read manager bridge state from {}",
            path.display()
        )
    })?;
    let state: ManagerBridgeStateFile = serde_json::from_str(&raw).with_context(|| {
        format!(
            "Failed to parse manager bridge state from {}",
            path.display()
        )
    })?;
    if state.version != MANAGER_BRIDGE_STATE_VERSION {
        bail!(
            "Unsupported manager bridge state version {} in {}",
            state.version,
            path.display()
        );
    }
    Ok(state.active_tasks)
}

fn save_bridge_state(path: &Path, active_tasks: &HashMap<String, ActiveTaskState>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }

    let contents = serde_json::to_string_pretty(&ManagerBridgeStateFile {
        version: MANAGER_BRIDGE_STATE_VERSION,
        active_tasks: active_tasks.clone(),
    })
    .context("Failed to serialize manager bridge state")?;

    let tmp_path = path.with_extension("json.tmp");
    std::fs::write(&tmp_path, contents)
        .with_context(|| format!("Failed to write {}", tmp_path.display()))?;
    std::fs::rename(&tmp_path, path)
        .with_context(|| format!("Failed to update {}", path.display()))?;
    Ok(())
}

fn build_auth_config(args: &ListenArgs) -> AuthConfig {
    let auth = if let Some(api_key) = &args.api_key {
        AuthConfig::with_api_key(api_key.clone())
    } else if let Some(bearer_token) = &args.bearer_token {
        AuthConfig::with_bearer(bearer_token.clone())
    } else {
        AuthConfig::default()
    };

    if let Some(tenant_id) = &args.tenant_id {
        auth.with_tenant_id(tenant_id.clone())
    } else {
        auth
    }
}

async fn resolve_agent_choice(args: &ListenArgs) -> Result<AgentChoice> {
    if let Some(acp_cmd) = &args.acp_agent_cmd {
        let launch_cmd = AcpLaunchCommand::from_command_string(acp_cmd)
            .map_err(|err| anyhow!("Invalid --acp-agent-cmd: {err}"))?;
        return Ok(AgentChoice {
            agent: AgentSoftwareBuild {
                software: args.agent.unwrap_or(AgentSoftware::Acp),
                version: "latest".to_string(),
            },
            model: args.model.clone().unwrap_or_else(|| "default".to_string()),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Telegram bridge agent".to_string()),
            acp_stdio_launch_command: Some(launch_cmd),
        });
    }

    let catalog = LocalAgentCatalog::new(LocalAgentCatalogConfig {
        executable_paths: vec![],
        health_check_timeout: Duration::from_secs(5),
        query_third_party_apis: false,
        cache_ttl: Duration::from_secs(300),
        experimental_features: Vec::<ExperimentalFeature>::new(),
    })
    .get_catalog()
    .await
    .map_err(anyhow::Error::new)
    .context("Failed to discover local ACP-capable agents")?;

    let mut matches = catalog
        .agents
        .iter()
        .filter(|metadata| metadata.acp_stdio_launch_command.is_some())
        .filter(|metadata| match args.agent {
            Some(agent) => metadata.agent.software == agent,
            None => true,
        })
        .collect::<Vec<_>>();

    if let Some(model) = &args.model {
        matches.retain(|metadata| {
            metadata.default_model == *model
                || metadata.supported_models().iter().any(|supported| supported == model)
        });
    }

    let metadata = matches.into_iter().next().ok_or_else(|| {
        anyhow!(
            "No ACP-capable agent was discovered. Install an ACP wrapper or pass --acp-agent-cmd explicitly."
        )
    })?;

    let mut choice = metadata.to_agent_choice();
    if let Some(model) = &args.model {
        choice.model = model.clone();
    }
    Ok(choice)
}

fn deliver_messages(channel: &TelegramChannel, messages: Vec<ChannelMessage>) -> Result<()> {
    for message in messages {
        channel
            .send(&message)
            .map_err(|err| anyhow!("Telegram delivery failed: {err}"))?;
    }
    Ok(())
}

fn bridge_message(
    content: String,
    title: Option<String>,
    urgency: Urgency,
    category: Option<String>,
    conversation: Option<ConversationContext>,
) -> ChannelMessage {
    ChannelMessage {
        id: MessageId::new(),
        content,
        urgency,
        title,
        category,
        conversation,
    }
}

fn format_feedback_prompt(
    task_id: &str,
    chat_id: &str,
    state: &ActiveTaskState,
    feedback: &FeedbackResponse,
) -> ChannelMessage {
    let mut content = format!(
        "Task {task_id} needs input:\n\n{}",
        feedback.question.trim()
    );

    match feedback.feedback_type {
        FeedbackType::Question => {
            content.push_str("\n\nReply with your answer as plain text.");
        }
        FeedbackType::Confirmation => {
            content.push_str("\n\nReply with `yes` or `no`.");
        }
        FeedbackType::Options => {
            content.push_str("\n\nReply with the option number, option id, or exact label:");
            if let Some(options) = &feedback.options {
                for (index, option) in options.iter().enumerate() {
                    content.push_str(&format!(
                        "\n{}. {} [{}]",
                        index + 1,
                        option.label,
                        option.id
                    ));
                }
            }
        }
        FeedbackType::Information => {
            content.push_str("\n\nNo reply is required, but any follow-up message will be forwarded to the task once this notice is cleared.");
        }
    }

    bridge_message(
        content,
        Some("Feedback requested".to_string()),
        Urgency::Normal,
        Some("feedback_request".to_string()),
        Some(conversation_for_chat(chat_id, state.last_thread_id.clone())),
    )
}

fn terminal_status_message(
    task_id: &str,
    chat_id: &str,
    state: &ActiveTaskState,
    sessions: &TaskSessionsResponse,
) -> Option<ChannelMessage> {
    summarize_terminal_status(&sessions.sessions)?;
    Some(current_task_status_message(
        task_id,
        chat_id,
        state.last_thread_id.clone(),
        sessions,
    ))
}

fn conversation_for_chat(chat_id: &str, thread_id: Option<String>) -> ConversationContext {
    ConversationContext {
        conversation_id: chat_id.to_string(),
        thread_id,
        channel_type: "telegram".to_string(),
        reply_to: None,
    }
}

fn parse_feedback_response(feedback: &FeedbackResponse, reply: &str) -> Result<serde_json::Value> {
    let trimmed = reply.trim();
    if trimmed.is_empty() {
        bail!("Reply cannot be empty.");
    }

    match feedback.feedback_type {
        FeedbackType::Question => Ok(json!(trimmed)),
        FeedbackType::Information => Ok(json!(trimmed)),
        FeedbackType::Confirmation => parse_confirmation_reply(trimmed),
        FeedbackType::Options => parse_option_reply(feedback, trimmed),
    }
}

fn parse_confirmation_reply(reply: &str) -> Result<serde_json::Value> {
    let normalized = reply.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "y" | "yes" | "true" | "approve" | "approved" => Ok(json!(true)),
        "n" | "no" | "false" | "reject" | "rejected" => Ok(json!(false)),
        _ => bail!("Reply with `yes` or `no` for this confirmation request."),
    }
}

fn parse_option_reply(feedback: &FeedbackResponse, reply: &str) -> Result<serde_json::Value> {
    let options = feedback
        .options
        .as_ref()
        .ok_or_else(|| anyhow!("This feedback request did not include any options."))?;

    if let Ok(index) = reply.parse::<usize>() {
        if let Some(option) = options.get(index.saturating_sub(1)) {
            return Ok(json!(option.id));
        }
    }

    if let Some(option) = options.iter().find(|option| {
        option.id.eq_ignore_ascii_case(reply) || option.label.eq_ignore_ascii_case(reply)
    }) {
        return Ok(json!(option.id));
    }

    let valid = options
        .iter()
        .enumerate()
        .map(|(index, option)| format!("{}={} [{}]", index + 1, option.label, option.id))
        .collect::<Vec<_>>()
        .join(", ");
    bail!("Unrecognized option. Valid replies: {valid}");
}

fn is_status_query(reply: &str) -> bool {
    let normalized = reply.trim().to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "status"
            | "done"
            | "done?"
            | "is it done"
            | "is it done?"
            | "are you done"
            | "are you done?"
            | "what's the status"
            | "whats the status"
            | "what is the status"
            | "what is the status?"
    ) || normalized.contains("status update")
}

fn current_task_status_message(
    task_id: &str,
    chat_id: &str,
    thread_id: Option<String>,
    sessions: &TaskSessionsResponse,
) -> ChannelMessage {
    if let Some(final_status) = summarize_terminal_status(&sessions.sessions) {
        let (title, content, urgency) = match final_status {
            TerminalTaskStatus::Completed => (
                "Task completed".to_string(),
                format!("Task {task_id} completed successfully."),
                Urgency::Normal,
            ),
            TerminalTaskStatus::Failed(status) => (
                "Task ended".to_string(),
                format!("Task {task_id} finished with terminal session status `{status}`."),
                Urgency::High,
            ),
        };
        return bridge_message(
            content,
            Some(title),
            urgency,
            Some("task_terminal".to_string()),
            Some(conversation_for_chat(chat_id, thread_id)),
        );
    }

    let latest = sessions
        .sessions
        .last()
        .map(|session| session.status.as_str())
        .unwrap_or("queued");
    bridge_message(
        format!(
            "Task {task_id} is currently `{latest}`. I’ll keep forwarding feedback requests and completion updates here."
        ),
        Some("Task status".to_string()),
        Urgency::Low,
        Some("task_status".to_string()),
        Some(conversation_for_chat(chat_id, thread_id)),
    )
}

fn pick_promptable_session_id(sessions: &TaskSessionsResponse) -> Option<String> {
    sessions
        .sessions
        .iter()
        .rev()
        .find(|session| is_promptable_status(&session.status))
        .map(|session| session.id.clone())
}

fn is_promptable_status(status: &str) -> bool {
    matches!(status, "queued" | "provisioning" | "running" | "resuming")
}

fn summarize_terminal_status(sessions: &[TaskSessionInfo]) -> Option<TerminalTaskStatus> {
    if sessions.is_empty() || !sessions.iter().all(|session| is_terminal_status(&session.status)) {
        return None;
    }

    let final_status = sessions.last()?.status.clone();
    if sessions
        .iter()
        .any(|session| matches!(session.status.as_str(), "failed" | "cancelled" | "stopped"))
    {
        Some(TerminalTaskStatus::Failed(final_status))
    } else {
        Some(TerminalTaskStatus::Completed)
    }
}

fn is_terminal_status(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled" | "stopped")
}

enum TerminalTaskStatus {
    Completed,
    Failed(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{FeedbackLinks, FeedbackStatus, SessionStatus, TaskLinks};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    #[derive(Default, Clone)]
    struct FakeApi {
        state: Arc<Mutex<FakeApiState>>,
    }

    #[derive(Default)]
    struct FakeApiState {
        create_task_responses: VecDeque<CreateTaskResponse>,
        task_sessions: HashMap<String, TaskSessionsResponse>,
        pending_feedback: HashMap<String, Vec<FeedbackResponse>>,
        created_prompts: Vec<String>,
        prompted_sessions: Vec<(String, String)>,
        responded_feedback: Vec<(String, String, serde_json::Value)>,
    }

    #[async_trait]
    impl ManagerBridgeApi for FakeApi {
        async fn create_task(&self, request: &CreateTaskRequest) -> Result<CreateTaskResponse> {
            let mut state = self.state.lock().unwrap();
            state.created_prompts.push(request.prompt.clone());
            state
                .create_task_responses
                .pop_front()
                .ok_or_else(|| anyhow!("missing create_task response"))
        }

        async fn get_task_sessions(&self, task_id: &str) -> Result<TaskSessionsResponse> {
            self.state
                .lock()
                .unwrap()
                .task_sessions
                .get(task_id)
                .cloned()
                .ok_or_else(|| anyhow!("missing task sessions"))
        }

        async fn list_pending_feedback(&self, task_id: &str) -> Result<Vec<FeedbackResponse>> {
            Ok(self
                .state
                .lock()
                .unwrap()
                .pending_feedback
                .get(task_id)
                .cloned()
                .unwrap_or_default())
        }

        async fn respond_to_feedback(
            &self,
            task_id: &str,
            feedback_id: &str,
            request: &RespondToFeedbackRequest,
        ) -> Result<()> {
            self.state.lock().unwrap().responded_feedback.push((
                task_id.to_string(),
                feedback_id.to_string(),
                request.response.clone(),
            ));
            Ok(())
        }

        async fn prompt_session(
            &self,
            session_id: &str,
            request: &SessionPromptRequest,
        ) -> Result<SessionPromptResponse> {
            self.state
                .lock()
                .unwrap()
                .prompted_sessions
                .push((session_id.to_string(), request.prompt.clone()));
            Ok(SessionPromptResponse {
                session_id: session_id.to_string(),
                accepted: true,
                stop_reason: None,
                limit_chars: None,
                used_chars: None,
                current_chars: None,
                over_limit_by: None,
                remaining_chars: None,
            })
        }
    }

    fn sample_agent_choice() -> AgentChoice {
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "latest".to_string(),
            },
            model: "default".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("bridge".to_string()),
            acp_stdio_launch_command: Some(AcpLaunchCommand {
                binary: "mock-agent".into(),
                args: vec!["acp".to_string()],
            }),
        }
    }

    fn sample_create_task_response(task_id: &str) -> CreateTaskResponse {
        CreateTaskResponse {
            task_id: task_id.to_string(),
            session_ids: vec!["session-1".to_string()],
            status: SessionStatus::Queued,
            links: TaskLinks {
                self_link: "/api/v1/tasks/task-1".to_string(),
                events: "/api/v1/sessions/session-1/events".to_string(),
                logs: "/api/v1/sessions/session-1/logs".to_string(),
            },
            fleet: None,
        }
    }

    fn sample_feedback(feedback_type: FeedbackType) -> FeedbackResponse {
        FeedbackResponse {
            id: "feedback-1".to_string(),
            task_id: "task-1".to_string(),
            session_id: None,
            feedback_type,
            question: "Ship it?".to_string(),
            options: Some(vec![
                ah_rest_api_contract::FeedbackOption {
                    id: "yes".to_string(),
                    label: "Yes".to_string(),
                    description: None,
                },
                ah_rest_api_contract::FeedbackOption {
                    id: "no".to_string(),
                    label: "No".to_string(),
                    description: None,
                },
            ]),
            content_dir: None,
            status: FeedbackStatus::Pending,
            response: None,
            created_at: "2026-04-12T00:00:00Z".to_string(),
            updated_at: "2026-04-12T00:00:00Z".to_string(),
            expires_at: None,
            links: FeedbackLinks {
                self_link: "/api/v1/tasks/task-1/feedback/feedback-1".to_string(),
                respond: "/api/v1/tasks/task-1/feedback/feedback-1/respond".to_string(),
                content: None,
            },
        }
    }

    fn sample_sessions(task_id: &str, statuses: &[&str]) -> TaskSessionsResponse {
        TaskSessionsResponse {
            task_id: task_id.to_string(),
            total: statuses.len() as i64,
            sessions: statuses
                .iter()
                .enumerate()
                .map(|(index, status)| TaskSessionInfo {
                    id: format!("session-{index}"),
                    role: None,
                    iteration: None,
                    status: (*status).to_string(),
                    started_at: format!("2026-04-12T00:00:0{index}Z"),
                    ended_at: is_terminal_status(status)
                        .then(|| format!("2026-04-12T00:00:1{index}Z")),
                })
                .collect(),
        }
    }

    fn inbound_message(content: &str) -> InboundMessage {
        InboundMessage {
            content: content.to_string(),
            sender: "tester".to_string(),
            channel_type: "telegram".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: "chat-1".to_string(),
                thread_id: Some("42".to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
            }),
            timestamp: STARTUP_HISTORY_GRACE_SECS + 10,
        }
    }

    fn test_workspace_root() -> TempDir {
        TempDir::new().expect("tempdir")
    }

    #[tokio::test]
    async fn inbound_message_without_active_task_creates_task() {
        let api = FakeApi::default();
        api.state
            .lock()
            .unwrap()
            .create_task_responses
            .push_back(sample_create_task_response("task-1"));
        let workspace = test_workspace_root();
        let mut bridge = TelegramManagerBridge::new(
            api.clone(),
            workspace.path().to_path_buf(),
            "chat-1".to_string(),
            1,
            sample_agent_choice(),
        );

        let messages = bridge
            .handle_inbound_message(inbound_message("Investigate failing tests"))
            .await
            .expect("bridge handles create task");

        assert_eq!(
            api.state.lock().unwrap().created_prompts,
            vec!["Investigate failing tests"]
        );
        assert_eq!(
            bridge
                .active_tasks
                .get("chat-1")
                .expect("active task should be registered")
                .task_id,
            "task-1"
        );
        assert!(
            messages[0].content.contains("Created task task-1"),
            "expected task creation acknowledgement"
        );
    }

    #[tokio::test]
    async fn inbound_message_answers_pending_feedback_before_prompting_session() {
        let api = FakeApi::default();
        api.state.lock().unwrap().pending_feedback.insert(
            "task-1".to_string(),
            vec![sample_feedback(FeedbackType::Confirmation)],
        );
        let workspace = test_workspace_root();
        let mut bridge = TelegramManagerBridge::new(
            api.clone(),
            workspace.path().to_path_buf(),
            "chat-1".to_string(),
            1,
            sample_agent_choice(),
        );
        bridge.active_tasks.insert(
            "chat-1".to_string(),
            ActiveTaskState::new("task-1".to_string(), Some("42".to_string())),
        );

        bridge
            .handle_inbound_message(inbound_message("yes"))
            .await
            .expect("feedback response should succeed");

        assert_eq!(
            api.state.lock().unwrap().responded_feedback,
            vec![("task-1".to_string(), "feedback-1".to_string(), json!(true))]
        );
        assert!(api.state.lock().unwrap().prompted_sessions.is_empty());
    }

    #[tokio::test]
    async fn inbound_message_prompts_latest_running_session_when_feedback_is_clear() {
        let api = FakeApi::default();
        api.state.lock().unwrap().task_sessions.insert(
            "task-1".to_string(),
            sample_sessions("task-1", &["queued", "running"]),
        );
        let workspace = test_workspace_root();
        let mut bridge = TelegramManagerBridge::new(
            api.clone(),
            workspace.path().to_path_buf(),
            "chat-1".to_string(),
            1,
            sample_agent_choice(),
        );
        bridge.active_tasks.insert(
            "chat-1".to_string(),
            ActiveTaskState::new("task-1".to_string(), Some("42".to_string())),
        );

        bridge
            .handle_inbound_message(inbound_message("Use the semantic index first"))
            .await
            .expect("prompt should be routed");

        assert_eq!(
            api.state.lock().unwrap().prompted_sessions,
            vec![(
                "session-1".to_string(),
                "Use the semantic index first".to_string()
            )]
        );
    }

    #[tokio::test]
    async fn poll_updates_sends_feedback_once_and_clears_terminal_tasks() {
        let api = FakeApi::default();
        api.state.lock().unwrap().pending_feedback.insert(
            "task-1".to_string(),
            vec![sample_feedback(FeedbackType::Options)],
        );
        api.state.lock().unwrap().task_sessions.insert(
            "task-2".to_string(),
            sample_sessions("task-2", &["completed"]),
        );

        let workspace = test_workspace_root();
        let mut bridge = TelegramManagerBridge::new(
            api.clone(),
            workspace.path().to_path_buf(),
            "chat-1".to_string(),
            1,
            sample_agent_choice(),
        );
        bridge.active_tasks.insert(
            "chat-1".to_string(),
            ActiveTaskState::new("task-1".to_string(), Some("42".to_string())),
        );
        bridge.active_tasks.insert(
            "chat-2".to_string(),
            ActiveTaskState::new("task-2".to_string(), Some("77".to_string())),
        );

        let first_messages = bridge.poll_updates().await.expect("poll updates");
        let second_messages = bridge.poll_updates().await.expect("poll updates");

        assert_eq!(
            first_messages.len(),
            2,
            "expected feedback and completion updates"
        );
        assert!(
            first_messages
                .iter()
                .any(|msg| msg.content.contains("Reply with the option number"))
        );
        assert!(first_messages.iter().any(|msg| msg.content.contains("completed successfully")));
        assert_eq!(
            second_messages.len(),
            0,
            "feedback notification should not repeat"
        );
        assert!(
            !bridge.active_tasks.contains_key("chat-2"),
            "completed task should be cleared"
        );
    }

    #[tokio::test]
    async fn status_query_reports_progress_without_prompting_or_spawning() {
        let api = FakeApi::default();
        api.state.lock().unwrap().task_sessions.insert(
            "task-1".to_string(),
            sample_sessions("task-1", &["running"]),
        );
        let workspace = test_workspace_root();
        let mut bridge = TelegramManagerBridge::new(
            api.clone(),
            workspace.path().to_path_buf(),
            "chat-1".to_string(),
            1,
            sample_agent_choice(),
        );
        bridge.active_tasks.insert(
            "chat-1".to_string(),
            ActiveTaskState::new("task-1".to_string(), Some("42".to_string())),
        );

        let messages = bridge
            .handle_inbound_message(inbound_message("is it done?"))
            .await
            .expect("status query should succeed");

        assert_eq!(
            api.state.lock().unwrap().created_prompts,
            Vec::<String>::new()
        );
        assert!(api.state.lock().unwrap().prompted_sessions.is_empty());
        assert!(messages[0].content.contains("currently `running`"));
        assert!(bridge.active_tasks.contains_key("chat-1"));
    }

    #[tokio::test]
    async fn terminal_status_reply_clears_active_task_without_spawning_new_work() {
        let api = FakeApi::default();
        api.state.lock().unwrap().task_sessions.insert(
            "task-1".to_string(),
            sample_sessions("task-1", &["completed"]),
        );
        let workspace = test_workspace_root();
        let mut bridge = TelegramManagerBridge::new(
            api.clone(),
            workspace.path().to_path_buf(),
            "chat-1".to_string(),
            1,
            sample_agent_choice(),
        );
        bridge.active_tasks.insert(
            "chat-1".to_string(),
            ActiveTaskState::new("task-1".to_string(), Some("42".to_string())),
        );

        let messages = bridge
            .handle_inbound_message(inbound_message("is it done?"))
            .await
            .expect("terminal status query should succeed");

        assert_eq!(
            api.state.lock().unwrap().created_prompts,
            Vec::<String>::new()
        );
        assert!(api.state.lock().unwrap().prompted_sessions.is_empty());
        assert!(messages[0].content.contains("completed successfully"));
        assert!(!bridge.active_tasks.contains_key("chat-1"));
    }

    #[test]
    fn bridge_state_round_trip_preserves_active_tasks() {
        let workspace = test_workspace_root();
        let path = manager_bridge_state_path(workspace.path());
        let mut active_tasks = HashMap::new();
        let mut state = ActiveTaskState::new("task-1".to_string(), Some("42".to_string()));
        state.notified_feedback_ids.insert("feedback-1".to_string());
        active_tasks.insert("chat-1".to_string(), state);

        save_bridge_state(&path, &active_tasks).expect("save state");
        let restored = load_bridge_state(&path).expect("load state");

        assert_eq!(restored, active_tasks);
    }

    #[test]
    fn option_feedback_accepts_numeric_and_label_replies() {
        let feedback = sample_feedback(FeedbackType::Options);
        assert_eq!(
            parse_feedback_response(&feedback, "1").expect("numeric option"),
            json!("yes")
        );
        assert_eq!(
            parse_feedback_response(&feedback, "No").expect("label option"),
            json!("no")
        );
    }
}

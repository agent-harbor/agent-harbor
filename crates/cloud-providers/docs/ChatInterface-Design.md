# Chat Interface Design Document

## Status: MUST IMPLEMENT

This document specifies the trait architecture for chat-based AI service automation.
All implementers MUST follow this design. Deviations require explicit approval and
documentation updates.

## Overview

The chat interface system provides:

1. **Shared abstractions** for common operations across all chat services
2. **Capability discovery** to query what features a service supports
3. **Service-specific strongly-typed interfaces** for unique features
4. **Unified streaming model** that captures all service variations

## Architecture

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                          Application Layer                                   │
│   ah chat submit / ah agent ask-expert / research agent                     │
└─────────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│                       Shared Trait Interface                                 │
│  ┌──────────────┐  ┌────────────────────┐  ┌─────────────────────┐         │
│  │ChatInterface │  │ChatHistoryProvider │  │  ChatCapabilities   │         │
│  └──────────────┘  └────────────────────┘  └─────────────────────┘         │
└─────────────────────────────────────────────────────────────────────────────┘
                                    │
              ┌─────────────────────┼─────────────────────┐
              ▼                     ▼                     ▼
┌─────────────────────┐ ┌─────────────────────┐ ┌─────────────────────┐
│  Service-Specific   │ │  Service-Specific   │ │  Service-Specific   │
│  ChatGptService     │ │  ClaudeService      │ │  GeminiService      │
│  (Agent Mode, etc.) │ │  (Artifacts, etc.)  │ │  (Deep Research)    │
└─────────────────────┘ └─────────────────────┘ └─────────────────────┘
```

## Core Traits

### 1. ChatCapabilities - Feature Discovery

```rust
/// Reasoning depth, as `ask.thinking-level` names it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingLevel {
    Instant,
    Think,
    XThink,
    DeepThink,
}

/// Features that may be supported by chat services
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChatFeature {
    // === Response Modes ===
    /// Extended thinking/reasoning (Claude, Grok Think Mode)
    ExtendedThinking,
    /// Deep research with multi-step web search (Gemini, ChatGPT)
    DeepResearch,
    /// Agent mode for autonomous task execution (ChatGPT)
    AgentMode,
    /// Web search integration
    WebSearch,
    /// Code execution sandbox
    CodeExecution,

    // === Content Types ===
    /// Image generation (DALL-E, Grok Imagine)
    ImageGeneration,
    /// Video generation (Grok Imagine)
    VideoGeneration,
    /// File/document upload
    FileUpload,
    /// Voice input
    VoiceInput,

    // === UI Features ===
    /// Artifacts panel (Claude)
    Artifacts,
    /// Canvas/collaborative editing (ChatGPT, Gemini)
    Canvas,
    /// Model selection
    ModelSelection,

    // === Integrations ===
    /// MCP server connections (Claude)
    McpIntegration,
    /// External service connections (Google Workspace, etc.)
    ExternalIntegrations,

    // === History ===
    /// Chat history sidebar
    ChatHistory,
    /// Chat export functionality
    ChatExport,
    /// Chat sharing/publishing
    ChatSharing,
}

/// Capability discovery for chat services
pub trait ChatCapabilities: Send + Sync {
    /// Service identifier
    fn service_id(&self) -> &'static str;

    /// Human-readable service name
    fn display_name(&self) -> &'static str;

    /// Check if a specific feature is supported
    fn supports(&self, feature: ChatFeature) -> bool;

    /// Get all supported features
    fn supported_features(&self) -> HashSet<ChatFeature>;

    /// Get available models (if ModelSelection is supported)
    fn available_models(&self) -> Vec<ModelInfo> {
        vec![]
    }

    /// Get current subscription tier limitations
    fn tier_info(&self) -> Option<TierInfo> {
        None
    }

    /// The adapter as `Any`, so a caller can reach its service-specific
    /// interface (see Pattern 2: Service Downcasting). Every adapter
    /// implements it as `self`.
    fn as_any(&self) -> &dyn std::any::Any;
}

#[derive(Debug, Clone)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub description: Option<String>,
    /// Features specific to this model
    pub model_features: HashSet<ChatFeature>,
    /// Whether this model requires a paid tier
    pub requires_paid: bool,
}

#[derive(Debug, Clone)]
pub struct TierInfo {
    pub tier_name: String,
    pub is_paid: bool,
    pub rate_limits: Option<RateLimits>,
}

#[derive(Debug, Clone)]
pub struct RateLimits {
    pub messages_per_hour: Option<u32>,
    pub messages_per_day: Option<u32>,
    pub thinking_budget: Option<u32>,
}
```

### 2. ChatInterface - Core Prompt/Response

```rust
/// Core interface for chat prompt submission and response handling
#[async_trait]
pub trait ChatInterface: ChatCapabilities {
    // === Selectors (service-specific) ===

    /// Selector for the prompt input element
    fn input_selector(&self) -> Selector;

    /// Selector for the submit/send button
    fn submit_selector(&self) -> Selector;

    /// Selector for the stop generation button (if any)
    fn stop_selector(&self) -> Option<Selector>;

    /// Selector for response message containers
    fn response_container_selector(&self) -> Selector;

    /// Selector for messages by role
    fn message_selector(&self, role: MessageRole) -> Selector;

    /// Selector for streaming indicator (e.g., typing animation, stop button)
    fn streaming_indicator_selector(&self) -> Option<Selector>;

    // === Core Operations ===

    /// Submit a prompt and receive streaming events
    ///
    /// Returns a stream of ChatStreamEvent that the caller can consume.
    /// The stream completes when the response is finished or an error occurs.
    async fn submit_prompt(
        &self,
        page: &Page,
        prompt: &str,
        options: &SubmitOptions,
    ) -> Result<Pin<Box<dyn Stream<Item = ChatStreamEvent> + Send>>, ChatError>;

    /// Submit a prompt and wait for complete response (non-streaming)
    ///
    /// Convenience method that collects all stream events into a final response.
    async fn submit_and_wait(
        &self,
        page: &Page,
        prompt: &str,
        options: &SubmitOptions,
    ) -> Result<ChatResponse, ChatError> {
        // Default implementation collects stream events
        let stream = self.submit_prompt(page, prompt, options).await?;
        collect_stream_response(stream).await
    }

    /// Check if a response is currently being generated
    async fn is_streaming(&self, page: &Page) -> Result<bool, ChatError>;

    /// Stop the current generation
    async fn stop_generation(&self, page: &Page) -> Result<(), ChatError>;

    /// Get all messages visible in the current chat
    async fn enumerate_messages(&self, page: &Page) -> Result<Vec<ChatMessage>, ChatError>;

    /// Get the most recent assistant message
    async fn last_response(&self, page: &Page) -> Result<Option<ChatMessage>, ChatError> {
        let messages = self.enumerate_messages(page).await?;
        Ok(messages.into_iter().rev().find(|m| m.role == MessageRole::Assistant))
    }

    // === Model Selection (if supported) ===

    /// Select a specific model
    async fn select_model(&self, page: &Page, model_id: &str) -> Result<(), ChatError> {
        if !self.supports(ChatFeature::ModelSelection) {
            return Err(ChatError::FeatureNotSupported(ChatFeature::ModelSelection));
        }
        Err(ChatError::NotImplemented("select_model"))
    }

    /// Get the currently selected model
    async fn current_model(&self, page: &Page) -> Result<Option<String>, ChatError> {
        Ok(None)
    }

    // === Feature Activation (shared features) ===

    /// Enable or disable web search for the next prompt
    async fn set_web_search(&self, page: &Page, enabled: bool) -> Result<(), ChatError> {
        if !self.supports(ChatFeature::WebSearch) {
            return Err(ChatError::FeatureNotSupported(ChatFeature::WebSearch));
        }
        Err(ChatError::NotImplemented("set_web_search"))
    }

    /// Set the reasoning depth for the next prompt.
    ///
    /// The levels are those of `ask.thinking-level` (specs/Configuration.md).
    /// Each adapter maps them to the controls its service shows (its design's
    /// "Supported Features"); when the account does not offer the mapped
    /// control, it selects the deepest one offered and reports the substitution.
    async fn set_extended_thinking(
        &self,
        page: &Page,
        level: ThinkingLevel,
    ) -> Result<(), ChatError> {
        if !self.supports(ChatFeature::ExtendedThinking) {
            return Err(ChatError::FeatureNotSupported(ChatFeature::ExtendedThinking));
        }
        Err(ChatError::NotImplemented("set_extended_thinking"))
    }

    /// Start a deep research session.
    ///
    /// When the service stops for the user to review its research plan, the
    /// stream yields `ResearchPlanCreated { awaiting_approval: true, .. }`.
    /// With `options.plan_approval == PlanApproval::Auto` (the default) the
    /// adapter then accepts the plan as shown and research continues. With
    /// `PlanApproval::Caller` the stream yields nothing more until the caller
    /// answers through `respond_to_research_plan`; dropping the stream or
    /// calling `stop_generation` abandons the research, and nothing ever
    /// starts it without an accept.
    async fn start_deep_research(
        &self,
        page: &Page,
        query: &str,
        options: &DeepResearchOptions,
    ) -> Result<Pin<Box<dyn Stream<Item = ChatStreamEvent> + Send>>, ChatError> {
        if !self.supports(ChatFeature::DeepResearch) {
            return Err(ChatError::FeatureNotSupported(ChatFeature::DeepResearch));
        }
        Err(ChatError::NotImplemented("start_deep_research"))
    }

    /// Answer a research plan that is awaiting approval: start it as shown, or
    /// ask the service to revise it (the stream then yields a new
    /// `ResearchPlanCreated`)
    async fn respond_to_research_plan(
        &self,
        page: &Page,
        decision: ResearchPlanDecision,
    ) -> Result<(), ChatError> {
        if !self.supports(ChatFeature::DeepResearch) {
            return Err(ChatError::FeatureNotSupported(ChatFeature::DeepResearch));
        }
        Err(ChatError::NotImplemented("respond_to_research_plan"))
    }
}

/// Who answers a research plan that awaits approval
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlanApproval {
    /// The adapter accepts the plan as shown
    #[default]
    Auto,
    /// The caller answers through `respond_to_research_plan`
    Caller,
}

#[derive(Debug, Clone)]
pub enum ResearchPlanDecision {
    Accept,
    Revise { instructions: String },
}

/// Selector with fallback options
#[derive(Debug, Clone)]
pub struct Selector {
    /// Primary selector (prefer data-testid or aria-label)
    pub primary: String,
    /// Fallback selectors in priority order
    pub fallbacks: Vec<String>,
    /// Human-readable description for debugging
    pub description: String,
}

impl Selector {
    pub fn new(primary: impl Into<String>) -> Self {
        Self {
            primary: primary.into(),
            fallbacks: vec![],
            description: String::new(),
        }
    }

    pub fn with_fallback(mut self, fallback: impl Into<String>) -> Self {
        self.fallbacks.push(fallback.into());
        self
    }

    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }

    /// Get all selectors to try in order
    pub fn all(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.primary.as_str()).chain(self.fallbacks.iter().map(|s| s.as_str()))
    }
}
```

### 3. ChatHistoryProvider - History Management

```rust
/// Interface for managing chat history
#[async_trait]
pub trait ChatHistoryProvider: ChatCapabilities {
    // === Selectors ===

    /// Selector for the chat history sidebar/container
    fn sidebar_selector(&self) -> Selector;

    /// Selector for individual chat items in the sidebar
    fn chat_item_selector(&self) -> Selector;

    /// Selector for the "new chat" button
    fn new_chat_selector(&self) -> Selector;

    // === Operations ===

    /// List available chat sessions from the sidebar
    async fn list_chats(
        &self,
        page: &Page,
        options: &ListChatsOptions,
    ) -> Result<Vec<ChatSummary>, ChatError>;

    /// Load a specific chat by ID
    ///
    /// Returns a ChatSession bound to `page`, which holds the page while it
    /// lives (see `ChatSession`).
    async fn load_chat(
        &self,
        page: &Page,
        chat_id: &str,
    ) -> Result<ChatSession, ChatError>;

    /// Create a new chat session bound to `page`
    async fn new_chat(&self, page: &Page) -> Result<ChatSession, ChatError>;

    /// Delete a chat
    async fn delete_chat(&self, page: &Page, chat_id: &str) -> Result<(), ChatError>;

    /// Rename a chat
    async fn rename_chat(
        &self,
        page: &Page,
        chat_id: &str,
        new_title: &str,
    ) -> Result<(), ChatError>;

    /// Export one chat (if ChatExport is supported): open it, read its whole
    /// history from the page, scrolling back to its first message, and
    /// serialize that conversation in `format`. The result holds this chat
    /// only. A provider's account-wide data export (a settings page that mails
    /// an archive of every chat later) is a different operation and never
    /// implements this one.
    async fn export_chat(
        &self,
        page: &Page,
        chat_id: &str,
        format: ExportFormat,
    ) -> Result<ExportedChat, ChatError> {
        if !self.supports(ChatFeature::ChatExport) {
            return Err(ChatError::FeatureNotSupported(ChatFeature::ChatExport));
        }
        Err(ChatError::NotImplemented("export_chat"))
    }

    /// Share a chat (if ChatSharing is supported)
    async fn share_chat(
        &self,
        page: &Page,
        chat_id: &str,
        options: &ShareOptions,
    ) -> Result<ShareResult, ChatError> {
        if !self.supports(ChatFeature::ChatSharing) {
            return Err(ChatError::FeatureNotSupported(ChatFeature::ChatSharing));
        }
        Err(ChatError::NotImplemented("share_chat"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Json,
}

#[derive(Debug, Clone)]
pub struct ExportedChat {
    /// The chat that was exported
    pub chat_id: String,
    pub title: Option<String>,
    pub format: ExportFormat,
    /// The serialized conversation, in `format`
    pub content: String,
    /// `true` only when the reader reached both the first message and the
    /// composer after the last turn; otherwise part of the history is missing
    pub complete: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ListChatsOptions {
    /// Maximum number of chats to return
    pub limit: Option<usize>,
    /// Offset for pagination (if supported)
    pub offset: Option<usize>,
    /// Filter by date range
    pub after: Option<DateTime<Utc>>,
    pub before: Option<DateTime<Utc>>,
    /// Search query (if supported)
    pub search: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChatSummary {
    /// Unique identifier for the chat
    pub id: String,
    /// Chat title (may be auto-generated from first message)
    pub title: Option<String>,
    /// Preview of the first/last message
    pub preview: Option<String>,
    /// When the chat was created
    pub created_at: Option<DateTime<Utc>>,
    /// When the chat was last updated
    pub updated_at: Option<DateTime<Utc>>,
    /// Number of messages (if known)
    pub message_count: Option<usize>,
    /// Model used in this chat (if known)
    pub model: Option<String>,
    /// URL to this chat
    pub url: Option<String>,
}

/// A loaded chat session with message access.
///
/// A session is bound to the page it was opened on: it keeps that page's
/// handle, and its operations take no other page. Proposed: a page has at most one live
/// session, and the session holds the page until it is dropped: `load_chat` or
/// `new_chat` on a held page, and every `ChatInterface`, `ChatHistoryProvider`
/// or service-specific ([§ 5](#5-service-specific-interfaces)) operation on it
/// that does not come through its session, fails with `ChatError::PageInUse`
/// and leaves the page as it was. The session does not expose the
/// service-specific operations, so its holder calls them on the page before
/// opening the session or after dropping it.
/// The hold belongs to the page, not to the adapter instance or the caller, so
/// two adapters or two callers sharing one page are refused the same way. A
/// caller that needs two conversations at once opens a page for each.
/// Before every operation the session checks that the page still shows its
/// conversation (the page URL resolves to `id` on `service_id`, and the
/// signed-in account is `account`, the account identifier `verifyLogin`
/// reports; see [Agent-Browser-Profiles.md § Login Acquisition Workflow, "The expected account"](../../../specs/Agent-Browsers/Agent-Browser-Profiles.md#login-acquisition-workflow)),
/// and fails with `ChatError::ConversationMismatch` otherwise; it
/// never submits into, or reads messages from, a page that has moved. A new chat has no `id` until its first
/// submission is acknowledged; the session then adopts the conversation ID the
/// service assigns and checks it from then on.
///
/// The session does not hand out its `ChatInterface`, and a caller that has
/// opened a session on a page performs that page's chat operations through the
/// session until it drops it. `submit` borrows the session mutably for as long
/// as its stream lives, so no other operation of the session runs while a response is being
/// observed. Before each event it yields, the stream checks that the page still
/// shows the session's conversation; if it does not, the stream ends with
/// `ChatError::ConversationMismatch` and emits no further text. Dropping the
/// stream stops the observer on the page; it does not stop the service's
/// generation. `messages` is the snapshot taken when the chat was loaded or by
/// the last `refresh_messages`; a submission does not change it.
///
/// The fields the check compares against are private and fixed when the
/// session is opened; `id` is set by the session alone, when it adopts the
/// assigned conversation ID. A caller reads them through the accessors and
/// cannot point an open session at another conversation or account.
pub struct ChatSession {
    id: Option<String>,
    title: Option<String>,
    service_id: String,
    /// The provider account the session was opened under
    account: String,
    url: String,
    /// The page this session is bound to
    page: Page,
    /// Messages loaded from the chat
    messages: Vec<ChatMessage>,
    /// The service's chat interface; private, so every page operation goes
    /// through the session
    interface: Arc<dyn ChatInterface>,
}

impl ChatSession {
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn service_id(&self) -> &str {
        &self.service_id
    }

    pub fn account(&self) -> &str {
        &self.account
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Get loaded messages
    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }

    /// Refresh messages from the session's page
    pub async fn refresh_messages(&mut self) -> Result<(), ChatError> {
        self.verify_page().await?;
        self.messages = self.interface.enumerate_messages(&self.page).await?;
        Ok(())
    }

    /// Submit a prompt in this session
    pub async fn submit(
        &mut self,
        prompt: &str,
        options: &SubmitOptions,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<ChatStreamEvent, ChatError>> + Send + '_>>, ChatError> {
        self.verify_page().await?;
        // The returned stream borrows `self` and re-checks the page before each event
        self.observed_submission(prompt, options).await
    }

    /// Fails with `ConversationMismatch` unless the page shows this session's
    /// conversation under this session's account
    async fn verify_page(&self) -> Result<(), ChatError>;

    /// Submits on the session's page and observes the response element of this
    /// submission (see [DOM Observation Strategy](#dom-observation-strategy))
    async fn observed_submission(
        &mut self,
        prompt: &str,
        options: &SubmitOptions,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<ChatStreamEvent, ChatError>> + Send + '_>>, ChatError>;
}
```

### 4. Streaming Event Model

```rust
/// Unified streaming events for chat interfaces
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ChatStreamEvent {
    // === Lifecycle Events ===

    /// Stream started
    Started {
        message_id: Option<String>,
        model: Option<String>,
        timestamp: DateTime<Utc>,
    },

    /// Stream completed successfully
    Completed {
        message_id: Option<String>,
        usage: Option<TokenUsage>,
        duration_ms: Option<u64>,
    },

    /// Generation stopped before the service finished the response
    /// (`stop_generation`, the service, or a lost session); the text emitted
    /// so far is partial. Never reported as `Completed`
    Stopped {
        message_id: Option<String>,
    },

    /// Stream failed
    Failed {
        error: String,
        error_code: Option<String>,
        recoverable: bool,
    },

    // === Thinking/Reasoning Events ===

    /// Thinking content delta (Claude extended thinking, Grok reasoning models)
    ThinkingDelta {
        content: String,
        /// Whether this is summarized (Claude 4) or full thinking
        summarized: bool,
    },

    /// Thinking phase completed
    ThinkingComplete {
        token_count: Option<usize>,
        duration_ms: Option<u64>,
    },

    // === Research Events (Deep Research) ===

    /// Research plan created. `awaiting_approval` is true when the service
    /// will not start research until the plan is accepted
    ResearchPlanCreated {
        steps: Vec<ResearchStep>,
        estimated_duration: Option<Duration>,
        awaiting_approval: bool,
    },

    /// Research step progress
    ResearchStepUpdate {
        step_index: usize,
        status: ResearchStepStatus,
        detail: Option<String>,
    },

    /// Research source found
    ResearchSource {
        url: String,
        title: Option<String>,
        snippet: Option<String>,
        relevance: Option<f32>,
    },

    // === Response Content Events ===

    /// Main response text delta: text appended after everything emitted so far
    TextDelta {
        content: String,
    },

    /// The whole response text so far, replacing everything emitted before
    /// (the page re-rendered text that was already emitted)
    TextReplace {
        content: String,
    },

    /// Code block started
    CodeBlockStart {
        language: Option<String>,
        filename: Option<String>,
    },

    /// Code content delta
    CodeDelta {
        content: String,
    },

    /// Code block ended
    CodeBlockEnd,

    // === Tool/Function Events ===

    /// Tool call initiated
    ToolCallStart {
        tool_id: String,
        tool_name: String,
        arguments: serde_json::Value,
    },

    /// Tool execution completed
    ToolCallEnd {
        tool_id: String,
        result: serde_json::Value,
        success: bool,
    },

    // === Artifact Events (Claude) ===

    /// Artifact creation started
    ArtifactStart {
        artifact_id: String,
        artifact_type: ArtifactType,
        title: Option<String>,
    },

    /// Artifact content delta
    ArtifactDelta {
        artifact_id: String,
        content: String,
    },

    /// Artifact completed
    ArtifactEnd {
        artifact_id: String,
    },

    // === Image/Media Events ===

    /// Image generation started
    ImageGenerationStart {
        prompt: String,
        count: usize,
    },

    /// Image generated
    ImageGenerated {
        url: String,
        index: usize,
        revised_prompt: Option<String>,
    },

    // === Citation Events ===

    /// Citation/source reference
    Citation {
        index: usize,
        url: String,
        title: Option<String>,
        snippet: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResearchStep {
    pub index: usize,
    pub description: String,
    pub query: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ResearchStepStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ArtifactType {
    Code { language: String },
    Document,
    Html,
    Svg,
    Mermaid,
    React,
    Markdown,
    Other(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: Option<usize>,
    pub output_tokens: Option<usize>,
    pub thinking_tokens: Option<usize>,
    pub cache_read_tokens: Option<usize>,
    pub cache_write_tokens: Option<usize>,
}
```

**How a stream ends.** Every stream ends with exactly one terminal item, and
nothing follows it: `Completed`, `Stopped` or `Failed`, or on a session stream
an `Err`. `Started` and the content events never end a stream. The two
channels report different things:

- **`Failed`** reports what the page or the service shows about this
  response: no response before the timeout, a signed-out page, an error
  message from the service, a page automation failure. It is the same event on
  `ChatInterface::submit_prompt` and on `ChatSession::submit`, which forwards
  the interface's events unchanged.
- **`Err(ChatError)`** is yielded only by a session stream, and only as
  `ConversationMismatch`: the page shows another conversation, or another
  signed-in account, a condition only the session can check. A signed-out page
  is a `Failed`, as above. Errors before the
  first event (`PageInUse`, a failed submission) are the `Err` of the call
  itself, not stream items.

Dropping a stream before its terminal item stops the observer, as § 3 states,
and yields nothing further.

### 5. Service-Specific Interfaces

Each service has a strongly-typed interface for its unique features:

```rust
// === ChatGPT-Specific ===

/// ChatGPT-specific operations
#[async_trait]
pub trait ChatGptService: ChatInterface + ChatHistoryProvider {
    /// Enable Agent Mode for autonomous task execution
    async fn set_agent_mode(&self, page: &Page, enabled: bool) -> Result<(), ChatError>;

    /// Enable Canvas mode for collaborative editing
    async fn open_canvas(&self, page: &Page) -> Result<(), ChatError>;

    /// Switch to Codex interface
    async fn open_codex(&self, page: &Page) -> Result<(), ChatError>;

    /// Get available GPTs/custom agents
    async fn list_gpts(&self, page: &Page) -> Result<Vec<GptInfo>, ChatError>;

    /// Select a GPT
    async fn select_gpt(&self, page: &Page, gpt_id: &str) -> Result<(), ChatError>;
}

// === Claude-Specific ===

/// Claude.ai-specific operations
#[async_trait]
pub trait ClaudeService: ChatInterface + ChatHistoryProvider {
    /// Read the Effort level the model menu shows ("Low" .. "Max")
    async fn current_effort(&self, page: &Page) -> Result<String, ChatError>;

    /// Get thinking content from last response
    async fn get_thinking_content(&self, page: &Page) -> Result<Option<String>, ChatError>;

    /// List artifacts in current chat
    async fn list_artifacts(&self, page: &Page) -> Result<Vec<ArtifactInfo>, ChatError>;

    /// Open artifact panel for specific artifact
    async fn open_artifact(&self, page: &Page, artifact_id: &str) -> Result<(), ChatError>;

    /// Run artifact (for executable artifacts like React)
    async fn run_artifact(&self, page: &Page, artifact_id: &str) -> Result<(), ChatError>;

    /// List projects
    async fn list_projects(&self, page: &Page) -> Result<Vec<ProjectInfo>, ChatError>;

    /// Select project
    async fn select_project(&self, page: &Page, project_id: &str) -> Result<(), ChatError>;

    /// Get MCP server status
    async fn mcp_status(&self, page: &Page) -> Result<Vec<McpServerInfo>, ChatError>;
}

// === Gemini-Specific ===

/// Google Gemini-specific operations
#[async_trait]
pub trait GeminiService: ChatInterface + ChatHistoryProvider {
    /// Start Deep Research with custom options
    async fn start_deep_research_extended(
        &self,
        page: &Page,
        query: &str,
        options: &GeminiResearchOptions,
    ) -> Result<Pin<Box<dyn Stream<Item = ChatStreamEvent> + Send>>, ChatError>;

    /// List available Gems (custom personas)
    async fn list_gems(&self, page: &Page) -> Result<Vec<GemInfo>, ChatError>;

    /// Select a Gem
    async fn select_gem(&self, page: &Page, gem_id: &str) -> Result<(), ChatError>;

    /// Connect Google Workspace
    async fn connect_workspace(
        &self,
        page: &Page,
        services: &[GoogleService],
    ) -> Result<(), ChatError>;

    /// Choose a row of the mode picker
    async fn set_quality_mode(&self, page: &Page, mode: GeminiMode) -> Result<(), ChatError>;
}

#[derive(Debug, Clone, Copy)]
pub enum GeminiMode {
    Auto,
    EverydayHelp,
    DeeperAnalysis,
    CodeAndComplexWork,
}

#[derive(Debug, Clone, Copy)]
pub enum GoogleService {
    Gmail,
    Drive,
    Calendar,
    Docs,
}

// === Grok-Specific ===

/// Grok/xAI-specific operations
#[async_trait]
pub trait GrokService: ChatInterface + ChatHistoryProvider {
    /// Get thinking content from last response
    async fn get_thinking_content(&self, page: &Page) -> Result<Option<String>, ChatError>;

    /// Enable Imagine mode for image/video generation
    async fn open_imagine(&self, page: &Page) -> Result<(), ChatError>;

    /// Generate image with Grok Imagine
    async fn generate_image(
        &self,
        page: &Page,
        prompt: &str,
        options: &GrokImageOptions,
    ) -> Result<Vec<GeneratedImage>, ChatError>;

    /// Access real-time X/Twitter data in response
    async fn set_realtime_data(&self, page: &Page, enabled: bool) -> Result<(), ChatError>;
}
```

## Implementation Patterns

### Pattern 1: Feature-Gated Methods

Methods that require specific features should check capabilities:

```rust
async fn set_web_search(&self, page: &Page, enabled: bool) -> Result<(), ChatError> {
    // First check if feature is supported
    if !self.supports(ChatFeature::WebSearch) {
        return Err(ChatError::FeatureNotSupported(ChatFeature::WebSearch));
    }

    // Service-specific implementation
    let selector = self.web_search_toggle_selector();
    // ... toggle the feature
    Ok(())
}
```

### Pattern 2: Service Downcasting

When you need service-specific features:

```rust
async fn use_service_specific_features(
    service: &dyn ChatInterface,
    page: &Page,
) -> Result<(), ChatError> {
    // Check if this is a Claude service
    if let Some(claude) = service.as_any().downcast_ref::<ClaudeAdapter>() {
        // Use Claude-specific features
        claude.current_effort(page).await?;
        claude.list_artifacts(page).await?;
    }

    // Check if this is a Gemini service
    if let Some(gemini) = service.as_any().downcast_ref::<GeminiAdapter>() {
        // Use Gemini-specific features
        gemini.select_gem(page, "research-assistant").await?;
    }

    Ok(())
}
```

### Pattern 3: Unified Feature Access

For features that exist across multiple services:

```rust
/// Unified deep research that works across services
async fn deep_research(
    service: &dyn ChatInterface,
    page: &Page,
    query: &str,
) -> Result<ResearchReport, ChatError> {
    if !service.supports(ChatFeature::DeepResearch) {
        // Fall back to regular prompt with search
        if service.supports(ChatFeature::WebSearch) {
            service.set_web_search(page, true).await?;
            let response = service.submit_and_wait(page, query, &Default::default()).await?;
            return Ok(ResearchReport::from_response(response));
        }
        return Err(ChatError::FeatureNotSupported(ChatFeature::DeepResearch));
    }

    // Use native deep research
    let stream = service.start_deep_research(page, query, &Default::default()).await?;
    collect_research_report(stream).await
}
```

## DOM Observation Strategy

For streaming observation, implementations use a MutationObserver on the one
response element that belongs to this submission, and emit text by comparing
that element's whole text with what has already been emitted:

- **Which element.** Before submitting, the adapter marks the user turns
  (`message_selector(MessageRole::User)`) and the response containers already
  on the page (a per-submission attribute set on each). The submission's turn
  is the last user turn in document order; it carries no mark, and its text,
  with whitespace collapsed, is the submitted prompt. Re-mounting strips the
  mark, so the text tells the submission's turn from an earlier turn
  re-mounted at the end before the new turn appears. The response element is the first `response_selector` match without a mark that
  follows that turn in document order. An unmarked element before the turn (an
  earlier turn re-mounted by virtualization) is never chosen. While the
  last user turn is not the submission's, the observer has no element and
  emits nothing, so the stream ends with `Failed` at the timeout, never with
  another turn's text. Observation never starts on a match found by its
  position: earlier turns may be removed, inserted or virtualized while the
  response streams.
- **Re-resolution.** After every batch of mutations the observer resolves the
  response element again by the same rule, not only when the observed element
  leaves the document. When it resolves another element (the page re-rendered
  the turn), it reads that element's whole text, which the next rule then
  emits as a `TextDelta` or a `TextReplace`.
- **What is emitted.** After each batch of mutations the observer reads the
  element's whole text (`innerText`, so added element subtrees count). When it
  extends the emitted text, the new suffix is a `TextDelta`. When it does not
  (the page re-rendered earlier text), the whole text is a `TextReplace`. A
  batch that changes nothing emits nothing.
- **The check at the end.** When the response is complete, the adapter extracts
  the final message the way `enumerate_messages` does. If it differs from the
  emitted text, the adapter emits a `TextReplace` with the extracted text before
  `Completed`. Concatenating the `TextDelta`s since the last `TextReplace`
  (or since `Started`) therefore always yields the final response.
- **No generated source.** The selectors, the mark and the prompt are passed to the page
  script as serialized arguments, never formatted into its source.

```rust
/// Observe the response element of one submission and emit text events.
/// `mark` names the attribute set on the user turns and response containers
/// that existed before it; `prompt` is the submitted text.
async fn observe_streaming(
    page: &Page,
    user_turn_selector: &str,
    response_selector: &str,
    mark: &str,
    prompt: &str,
    callback: impl Fn(ChatStreamEvent) + Send + 'static,
) -> Result<ObserverHandle, ChatError> {
    const OBSERVE_JS: &str = r#"
        ({ userSelector, selector, mark, prompt }) => {
            const squash = (text) => text.replace(/\s+/g, ' ').trim();
            const wanted = squash(prompt);
            const resolve = () => {
                const turn = [...document.querySelectorAll(userSelector)].at(-1);
                if (!turn || turn.hasAttribute(mark)) return null;
                if (squash(turn.innerText) !== wanted) return null;
                return [...document.querySelectorAll(selector)].find((el) =>
                    !el.hasAttribute(mark) &&
                    (turn.compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING));
            };
            let target = null;
            let emitted = '';
            const flush = () => {
                target = resolve();
                if (!target) return;
                const text = target.innerText;
                if (text === emitted) return;
                if (text.startsWith(emitted)) {
                    window.__streamCallback({ type: 'text_delta', content: text.slice(emitted.length) });
                } else {
                    window.__streamCallback({ type: 'text_replace', content: text });
                }
                emitted = text;
            };
            const observer = new MutationObserver(flush);
            observer.observe(document.body, { childList: true, subtree: true, characterData: true });
            flush();
            return observer;
        }
    "#;
    page.evaluate(
        OBSERVE_JS,
        json!({
            "userSelector": user_turn_selector,
            "selector": response_selector,
            "mark": mark,
            "prompt": prompt,
        }),
    )
        .await?;
    // Forward callbacks as TextDelta / TextReplace
    // ...
}
```

## Error Handling

An operation reports only what it observed or did. `Ok(())` means the action
took effect, as the page shows afterwards. An empty list or `None` means the
page was read and shows none. An element the operation needs that the page
does not show is `ElementNotFound`, a feature the account or service lacks is
`FeatureNotSupported`, and an operation the adapter does not perform is
`NotImplemented`. No operation returns a success it did not observe.

```rust
#[derive(Debug, Error)]
pub enum ChatError {
    #[error("Feature not supported: {0:?}")]
    FeatureNotSupported(ChatFeature),

    #[error("Not implemented: {0}")]
    NotImplemented(&'static str),

    /// An argument outside the range the service accepts
    #[error("Invalid parameter: {0}")]
    InvalidParameter(&'static str),

    #[error("Not authenticated")]
    NotAuthenticated,

    #[error("Session expired")]
    SessionExpired,

    #[error("Rate limited: retry after {retry_after:?}")]
    RateLimited { retry_after: Option<Duration> },

    #[error("Element not found: {selector}")]
    ElementNotFound { selector: String },

    #[error("Timeout waiting for {operation}")]
    Timeout { operation: String },

    #[error("Navigation failed: {url}")]
    NavigationFailed { url: String },

    /// The page is held by another live `ChatSession`
    #[error("Page is held by another chat session")]
    PageInUse,

    #[error("Page shows {found:?}, not this session's conversation {expected:?}")]
    ConversationMismatch { expected: Option<String>, found: Option<String> },

    #[error("Streaming error: {0}")]
    StreamingError(String),

    #[error("Page error: {0}")]
    PageError(#[from] playwright::Error),

    #[error("Service error: {message}")]
    ServiceError { message: String, code: Option<String> },
}
```

## Testing Strategy

Each implementation must provide:

1. **Selector tests** - Verify selectors find expected elements
2. **Capability tests** - Verify feature support flags are accurate
3. **Mock integration tests** - Test against mock chat service
4. **Live integration tests** (optional) - Test against real service with auth
5. **Streaming contract suite** - One shared suite, run against every adapter
   on a mock page built from that adapter's selectors, that holds the adapter
   to the guarantees of [§ 3](#3-chathistoryprovider---history-management),
   [§ 4](#4-streaming-event-model) and the
   [DOM Observation Strategy](#dom-observation-strategy). Each scenario asserts
   the exact event sequence and the final text:
   - a conversation that already has several assistant turns: only the new
     turn's text is emitted;
   - a response element that appears only after a delay;
   - a stop during generation: `Stopped`, never `Completed`;
   - no response before the timeout: `Failed`, never `Completed` and no text;
   - a re-render that replaces the response element or rewrites earlier text:
     the `TextDelta`s since the last `TextReplace` concatenate to the final
     text, with nothing lost or repeated;
   - earlier turns removed or inserted while the response streams, including
     an earlier turn re-mounted without its mark before the new response
     element appears: only the new turn's text is emitted;
   - the most recent earlier turn and its response re-mounted without their
     marks after the submit and before the new user turn appears: nothing is
     emitted until the new turn is on the page, then only its text;
   - navigation to another conversation, or a different signed-in account,
     during streaming: the stream ends with `ConversationMismatch`;
   - a signed-out page during streaming: `Failed`;
   - two consecutive submissions: each stream carries only its own turn;
   - a second session opened on a page a live session holds, a
     `ChatInterface` call and a service-specific call (one that changes the
     page, such as `select_gpt` or `run_artifact`) on that page from outside
     the session, each while the first session's response streams: each
     fails with `PageInUse`, the
     page is unchanged, and the first stream carries only its own turn to
     `Completed`; after the first session is dropped, a new session opens on
     the page.

See individual service design documents for specific test requirements. A
service's streaming milestone is complete only when its adapter passes the
streaming contract suite.

## File Organization

```
crates/cloud-providers/
├── src/
│   ├── lib.rs
│   ├── chat/
│   │   ├── mod.rs              # Re-exports
│   │   ├── traits.rs           # ChatInterface, ChatHistoryProvider, ChatCapabilities
│   │   ├── types.rs            # ChatMessage, ChatStreamEvent, etc.
│   │   ├── selector.rs         # Selector type with fallbacks
│   │   ├── error.rs            # ChatError
│   │   ├── stream.rs           # Stream utilities
│   │   ├── chatgpt/
│   │   │   ├── mod.rs
│   │   │   ├── adapter.rs      # ChatGptAdapter
│   │   │   ├── selectors.rs    # ChatGPT-specific selectors
│   │   │   └── service.rs      # ChatGptService impl
│   │   ├── claude/
│   │   │   ├── mod.rs
│   │   │   ├── adapter.rs      # ClaudeAdapter
│   │   │   ├── selectors.rs    # Claude-specific selectors
│   │   │   └── service.rs      # ClaudeService impl
│   │   ├── gemini/
│   │   │   └── ...
│   │   └── grok/
│   │       └── ...
│   └── coding_agents/          # Existing CloudProviderAdapter implementations
│       ├── codex.rs
│       ├── copilot.rs
│       └── ...
├── docs/
│   ├── ChatInterface-Design.md  # This document
│   ├── ChatGPT-Adapter.md       # ChatGPT implementation spec
│   ├── Claude-Adapter.md        # Claude implementation spec
│   ├── Gemini-Adapter.md        # Gemini implementation spec
│   └── Grok-Adapter.md          # Grok implementation spec
└── tests/
    ├── chat_interface_tests.rs
    ├── mock_chat_service.rs
    └── ...
```

## References

- [Cloud-Automation.status.md](../../../docs/archive/milestone-status/Cloud-Automation.md) - Overall status tracking
- [ChatGPT.status.md](../../../specs/Cloud-Providers/ChatGPT.status.md) - ChatGPT milestones
- [Claude-Code-Web.status.md](../../../docs/archive/milestone-status/Cloud-Providers/Claude-Code-Web.md) - Claude milestones
- [Gemini.status.md](../../../specs/Cloud-Providers/Gemini.status.md) - Gemini milestones
- [Grok.status.md](../../../specs/Cloud-Providers/Grok.status.md) - Grok milestones

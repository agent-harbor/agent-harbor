# ChatGPT Adapter Design Document

## Status: MUST IMPLEMENT

This document specifies the ChatGPT adapter implementation. Implementers MUST follow
this design and complete all milestones with their associated automated tests.

## Service Overview

| Property       | Value                               |
| -------------- | ----------------------------------- |
| Service ID     | `chatgpt`                           |
| Display Name   | ChatGPT                             |
| Primary URL    | `https://chatgpt.com`               |
| Authentication | Email, Google, Microsoft, Apple SSO |
| Guest Access   | Yes (limited)                       |

## Supported Features

| Feature            | Supported | Tier Required | Notes                       |
| ------------------ | --------- | ------------- | --------------------------- |
| `ExtendedThinking` | Yes       | Per account   | Power slider, top step Pro  |
| `DeepResearch`     | Yes       | Per account   | "+" › Deep research         |
| `AgentMode`        | Yes       | Plus/Pro      | Autonomous task execution   |
| `WebSearch`        | Yes       | Free          | "Search" toggle             |
| `CodeExecution`    | Yes       | Plus/Pro      | Code interpreter            |
| `ImageGeneration`  | Yes       | Plus/Pro      | DALL-E integration          |
| `FileUpload`       | Yes       | Free          | Images, documents           |
| `VoiceInput`       | Yes       | Free          | Voice mode button           |
| `Canvas`           | Yes       | Plus/Pro      | Collaborative editing       |
| `ModelSelection`   | Yes       | Free          | "Select ChatGPT model" menu |
| `ChatHistory`      | Yes       | Free          | Sidebar with conversations  |
| `ChatExport`       | Yes       | Free          | Conversation read from page |
| `ChatSharing`      | Yes       | Free          | Share chat link             |

## Reasoning and Deep Research

Reasoning depth is the "Power" slider in the "Select ChatGPT model" menu, five
steps whose top step is "Pro" (offered on the Pro, Business and Enterprise
plans). `set_extended_thinking` maps `Instant` to "Instant", `Think` to "High",
`XThink` to "Extra High" and `DeepThink` to "Pro"; when the account has no Pro
step it selects the highest step offered and reports why (`not_offered` by
plan, else `quota_exhausted`). Deep research is the "+" ("Add files and more")
menu's "Deep research" item, which a temporary chat does not offer. Which steps
an account offers is recorded per profile
(`specs/Agent-Browsers/Agent-Browser-Profiles.md`, "Account capabilities"). The
observed controls are in
`electron-app/src/main/browser-automation/adapters/docs/ChatGPT.design.md`,
"Live UI state".

## Selectors

### Core Selectors

```rust
impl ChatGptAdapter {
    fn input_selector(&self) -> Selector {
        Selector::new("[data-testid=\"prompt-textarea\"]")
            .with_fallback("#prompt-textarea")
            .with_fallback("textarea[placeholder*=\"Message\"]")
            .with_description("Main prompt input textarea")
    }

    fn submit_selector(&self) -> Selector {
        Selector::new("[data-testid=\"send-button\"]")
            .with_fallback("button[aria-label=\"Send\"]")
            .with_fallback("button[data-testid=\"send-button\"]")
            .with_description("Send message button")
    }

    fn stop_selector(&self) -> Option<Selector> {
        Some(
            Selector::new("[data-testid=\"stop-button\"]")
                .with_fallback("button[aria-label=\"Stop\"]")
                .with_fallback("button:has-text(\"Stop\")")
                .with_description("Stop generation button")
        )
    }

    fn response_container_selector(&self) -> Selector {
        Selector::new("[data-message-author-role=\"assistant\"]")
            .with_fallback(".agent-turn")
            .with_description("Assistant message container")
    }

    fn message_selector(&self, role: MessageRole) -> Selector {
        match role {
            MessageRole::User => Selector::new("[data-message-author-role=\"user\"]"),
            MessageRole::Assistant => Selector::new("[data-message-author-role=\"assistant\"]"),
            MessageRole::System => Selector::new("[data-message-author-role=\"system\"]"),
        }
    }

    fn streaming_indicator_selector(&self) -> Option<Selector> {
        Some(
            Selector::new("[data-testid=\"stop-button\"]")
                .with_description("Stop button visible = streaming")
        )
    }
}
```

### Authentication Selectors

```rust
// Logged-in detection
const LOGGED_IN_SELECTORS: &[&str] = &[
    "[data-testid=\"profile-button\"]",
    "img[alt*=\"User\"]",
    "button[aria-label=\"Open profile menu\"]",
];

// Logged-out detection
const LOGGED_OUT_SELECTORS: &[&str] = &[
    "[data-testid=\"login-button\"]",
    "a[href*=\"auth\"]",
    "button:has-text(\"Log in\")",
    "button:has-text(\"Sign up\")",
];

// Profile page (for verification)
const PROFILE_URL: &str = "https://chatgpt.com/settings";
const PROFILE_INDICATOR: &str = "[data-testid=\"settings-page\"]";
```

### History Selectors

```rust
fn sidebar_selector(&self) -> Selector {
    Selector::new("nav[aria-label=\"Chat history\"]")
        .with_fallback(".conversation-list")
        .with_fallback("[data-testid=\"chat-history\"]")
        .with_description("Chat history sidebar")
}

fn chat_item_selector(&self) -> Selector {
    Selector::new("a[href^=\"/c/\"]")
        .with_fallback("[data-testid=\"conversation-item\"]")
        .with_description("Individual chat item in sidebar")
}

fn new_chat_selector(&self) -> Selector {
    Selector::new("[data-testid=\"new-chat-button\"]")
        .with_fallback("a[href=\"/\"]")
        .with_description("New chat button")
}
```

### Feature Selectors

```rust
// Model and reasoning: the button's text is the current level, e.g. "Extra High"
const MODEL_SELECTOR_BUTTON: &str = "button[aria-label=\"Select ChatGPT model\"]";
const POWER_SLIDER: &str = "[data-model-picker-power-slider] [role=\"slider\"]"; // aria-valuenow 0..4

// Mode toggles
const SEARCH_TOGGLE: &str = "button:has-text(\"Search\")";
const ADD_MENU_BUTTON: &str = "button[aria-label=\"Add files and more\"]";
const DEEP_RESEARCH_ITEM: &str = "[data-mention-section-items] button:has-text(\"Deep research\")";
const AGENT_TOGGLE: &str = "button:has-text(\"Agent\")";
const CANVAS_BUTTON: &str = "button:has-text(\"Canvas\")";

// File upload
const ATTACH_BUTTON: &str = "button[aria-label=\"Attach\"]";
const FILE_INPUT: &str = "input[type=\"file\"]";
```

## URL Patterns

| Pattern                                     | Description           |
| ------------------------------------------- | --------------------- |
| `https://chatgpt.com/`                      | Home / New chat       |
| `https://chatgpt.com/c/{uuid}`              | Existing conversation |
| `https://chatgpt.com/g/{gpt-id}`            | Custom GPT            |
| `https://chatgpt.com/codex`                 | Codex interface       |
| `https://chatgpt.com/settings`              | Settings page         |
| `https://chatgpt.com/settings/DataControls` | Export controls       |

## Implementation Milestones

### M-ChatGPT-0: Login Verification

**Goal**: Verify that the browser profile is authenticated to ChatGPT.

**Dependencies**: M0.L (Manual Login Setup)

**Implementation**:

1. Navigate to `https://chatgpt.com/settings`
2. Wait for page load (max 10s)
3. Check for logged-in indicators (profile button, settings content)
4. If logged-out indicators found, return `NotAuthenticated` error

**Tests**: `test_chatgpt_login_verification`, `test_chatgpt_login_verification_signed_out`

```rust
#[tokio::test]
async fn test_chatgpt_login_verification() {
    let profile_path = test_profile_path("chatgpt-main");
    let adapter = ChatGptAdapter::new();

    let page = launch_with_profile(&profile_path).await?;

    // `chatgpt-main` is a profile signed in to the service; without it the test
    // cannot run and fails, it does not pass.
    let status = adapter.verify_login(&page).await?;
    assert!(
        matches!(status, LoginStatus::Authenticated { .. }),
        "a signed-in profile must verify as authenticated, got {status:?}"
    );
}

#[tokio::test]
async fn test_chatgpt_login_verification_signed_out() {
    let empty_profile = tempfile::tempdir()?;
    let adapter = ChatGptAdapter::new();

    let page = launch_with_profile(empty_profile.path()).await?;
    let result = adapter.verify_login(&page).await;

    assert!(
        matches!(result, Err(ChatError::NotAuthenticated)),
        "a profile with no session must verify as not authenticated, got {result:?}"
    );
}
```

**Acceptance Criteria**:

- [ ] `verify_login()` returns correct status
- [ ] Timeout after 10s if page doesn't load
- [ ] Works with headless browser

---

### M-ChatGPT-1: Chat History Listing

**Goal**: List available chats from the sidebar.

**Dependencies**: M-ChatGPT-0

**Implementation**:

1. Navigate to `https://chatgpt.com/`
2. Wait for sidebar to load
3. Query all chat items using `chat_item_selector()`
4. Extract chat ID, title, and URL from each item
5. Return list of `ChatSummary`

**Test**: `test_chatgpt_list_chats`

```rust
#[tokio::test]
async fn test_chatgpt_list_chats() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    let chats = adapter.list_chats(&page, &ListChatsOptions::default()).await?;

    // Test assertions:
    // - Returns Vec<ChatSummary> (may be empty for new accounts)
    // - Each chat has valid ID (extracted from URL)
    // - Each chat has URL matching pattern /c/{uuid}

    for chat in &chats {
        assert!(!chat.id.is_empty(), "Chat ID should not be empty");
        assert!(
            chat.url.as_ref().map(|u| u.contains("/c/")).unwrap_or(false),
            "Chat URL should match /c/ pattern"
        );
        println!("Chat: {} - {:?}", chat.id, chat.title);
    }
}
```

**Acceptance Criteria**:

- [ ] Returns list of chats from sidebar
- [ ] Extracts chat ID from URL
- [ ] Extracts chat title (may be truncated)
- [ ] Handles empty history gracefully

---

### M-ChatGPT-2: Load Chat Messages

**Goal**: Load and enumerate messages from a specific chat.

**Dependencies**: M-ChatGPT-1

**Implementation**:

1. Navigate to `https://chatgpt.com/c/{chat_id}`
2. Wait for messages to load
3. Query all message containers
4. For each message, extract role, content, and metadata
5. Return list of `ChatMessage`

**Test**: `test_chatgpt_load_chat_messages`

```rust
#[tokio::test]
async fn test_chatgpt_load_chat_messages() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    // First get a chat from history
    let chats = adapter.list_chats(&page, &ListChatsOptions { limit: Some(1), ..Default::default() }).await?;
    let chat = chats.first().expect("Need at least one chat for this test");

    // Load the chat
    let session = adapter.load_chat(&page, &chat.id).await?;
    let messages = session.messages();

    // Test assertions:
    // - Returns Vec<ChatMessage> with at least 2 messages (user + assistant)
    // - Messages have correct roles
    // - Messages have non-empty content

    assert!(messages.len() >= 2, "Chat should have at least 2 messages");

    let roles: Vec<_> = messages.iter().map(|m| &m.role).collect();
    assert!(roles.contains(&&MessageRole::User), "Should have user message");
    assert!(roles.contains(&&MessageRole::Assistant), "Should have assistant message");

    for msg in messages {
        assert!(!msg.content.is_empty(), "Message content should not be empty");
    }
}
```

**Acceptance Criteria**:

- [ ] Navigates to specific chat URL
- [ ] Extracts all visible messages
- [ ] Correctly identifies message roles
- [ ] Extracts message content (markdown)
- [ ] Handles code blocks correctly

---

### M-ChatGPT-3: New Chat Creation

**Goal**: Create a new chat session.

**Dependencies**: M-ChatGPT-0

**Implementation**:

1. Click new chat button
2. Wait for chat interface to reset
3. Verify URL changes to `/` or new `/c/{uuid}`
4. Return new `ChatSession`

**Test**: `test_chatgpt_new_chat`

```rust
#[tokio::test]
async fn test_chatgpt_new_chat() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    // Create new chat
    let session = adapter.new_chat(&page).await?;

    // Test assertions:
    // - Returns ChatSession
    // - Input field is empty and focused
    // - No messages in chat

    let messages = session.messages();
    assert!(messages.is_empty(), "New chat should have no messages");

    // Verify input is ready
    let input = page.query_selector(adapter.input_selector().primary).await?;
    assert!(input.is_some(), "Input should be visible");
}
```

**Acceptance Criteria**:

- [ ] Clicks new chat button
- [ ] Resets chat state
- [ ] Input is ready for typing

---

### M-ChatGPT-4: Prompt Submission (Non-Streaming)

**Goal**: Submit a prompt and wait for complete response.

**Dependencies**: M-ChatGPT-3

**Implementation**:

1. Record the assistant turns already on the page; none of them can be the
   answer to this prompt
2. Type prompt into input field and click send
3. Confirm the submission: the prompt has left the composer and appears as a
   new user turn, or generation has started. Until then nothing was sent; the
   adapter may retry the send. Once a send may have been received but is not
   confirmed, it is not retried until the page shows whether the prompt
   arrived, so a prompt is never submitted twice
4. Wait for a new assistant turn after that user turn, then for it to finish:
   the stop button has gone and the turn shows the service's finished-message
   controls (copy, regenerate)
5. Extract the text of that turn

The answer is that new turn and only that turn. When no new turn finishes
within the timeout, the result is `ChatError::Timeout`, never an empty or
earlier answer. When generation was stopped (by `stop_generation`, the service
or a lost session) before the turn finished, the result is the stopped outcome
of [ChatInterface-Design.md § Streaming Event Model](ChatInterface-Design.md#4-streaming-event-model),
not a completed answer.

**Test**: `test_chatgpt_submit_prompt`

```rust
#[tokio::test]
async fn test_chatgpt_submit_prompt() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    // Create new chat; the session holds the page, so the prompt goes through it
    let mut session = adapter.new_chat(&page).await?;

    // Submit a simple prompt
    let stream = session
        .submit("What is 2 + 2? Reply with just the number.", &SubmitOptions::default())
        .await?;
    let events: Vec<_> = stream.collect().await;

    assert!(events.iter().any(|e| matches!(e, Ok(ChatStreamEvent::Completed { .. }))));
    // collect_text: the last TextReplace followed by the TextDeltas after it
    let answer = collect_text(&events);
    assert!(!answer.is_empty(), "Response should not be empty");
    assert!(answer.contains("4"), "Response should contain '4'");
}
```

**Acceptance Criteria**:

- [ ] Types prompt into input
- [ ] Clicks send button
- [ ] Waits for response completion
- [ ] Extracts response text correctly
- [ ] Never returns an earlier assistant turn as the answer
- [ ] Reports a timeout or a stopped generation as such, not as a response

---

### M-ChatGPT-5: Streaming Observation

**Goal**: Observe streaming response token-by-token.

**Dependencies**: M-ChatGPT-4

**Implementation**:

1. Set up DOM mutation observer
2. Submit prompt
3. Yield `TextDelta` and `TextReplace` events as [ChatInterface-Design.md § DOM Observation Strategy](ChatInterface-Design.md#dom-observation-strategy) describes
4. Yield `ChatStreamEvent::Completed` only when the new turn finishes as
   M-ChatGPT-4 step 4 defines; yield `Stopped` when generation stopped before
   that, and `Failed` when no new turn appeared or the timeout passed

**Test**: `test_chatgpt_streaming`

```rust
#[tokio::test]
async fn test_chatgpt_streaming() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    adapter.new_chat(&page).await?;

    // Submit prompt and collect stream events
    let stream = adapter.submit_prompt(
        &page,
        "Count from 1 to 5, one number per line.",
        &SubmitOptions::default(),
    ).await?;

    let events: Vec<_> = stream.collect().await;

    // Test assertions:
    // - Received Started event
    // - Received multiple TextDelta events
    // - Received Completed event
    // - TextDeltas since the last TextReplace concatenate to the final response

    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::Started { .. })));
    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::Completed { .. })));

    let text_count = events.iter().filter(|e| matches!(e, ChatStreamEvent::TextDelta { .. })).count();
    assert!(text_count > 1, "Should have multiple text deltas");
}
```

**Acceptance Criteria**:

- [ ] Yields Started event
- [ ] Yields TextDelta events during generation
- [ ] Yields Completed only for a finished new turn; Stopped or Failed otherwise
- [ ] Stream can be collected into full response
- [ ] Passes the [streaming contract suite](ChatInterface-Design.md#testing-strategy)

---

### M-ChatGPT-6: Model Selection

**Goal**: Change the active model.

**Dependencies**: M-ChatGPT-0

**Implementation**:

1. Click model selector button
2. Wait for dropdown to open
3. Click desired model option
4. Verify model changed

**Test**: `test_chatgpt_model_selection`

```rust
#[tokio::test]
async fn test_chatgpt_model_selection() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    // Get available models
    let models = adapter.available_models();
    assert!(!models.is_empty(), "Should have available models");

    // Get current model
    let original = adapter.current_model(&page).await?;

    // Select a different model (if available)
    if models.len() > 1 {
        let target = models.iter()
            .find(|m| Some(&m.id) != original.as_ref())
            .expect("Should have alternative model");

        adapter.select_model(&page, &target.id).await?;

        let current = adapter.current_model(&page).await?;
        assert_eq!(current, Some(target.id.clone()));
    }
}
```

**Acceptance Criteria**:

- [ ] Opens model dropdown
- [ ] Lists available models
- [ ] Selects specified model
- [ ] Verifies selection changed

---

### M-ChatGPT-7: Web Search Toggle

**Goal**: Enable/disable web search for responses.

**Dependencies**: M-ChatGPT-4

**Implementation**:

1. Find search toggle button
2. Click to enable/disable
3. Verify toggle state changed

**Test**: `test_chatgpt_web_search`

```rust
#[tokio::test]
async fn test_chatgpt_web_search() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    adapter.new_chat(&page).await?;

    // Enable search
    adapter.set_web_search(&page, true).await?;

    // Submit a query that benefits from search
    let response = adapter.submit_and_wait(
        &page,
        "What is the current weather in San Francisco?",
        &SubmitOptions::default(),
    ).await?;

    // Response should contain citations or search indicators
    // Note: This test verifies the toggle works, not search quality
    assert!(!response.content.is_empty());
}
```

**Acceptance Criteria**:

- [ ] Finds search toggle
- [ ] Toggles search on/off
- [ ] Search state persists for prompt

---

### M-ChatGPT-8: Agent Mode (Plus/Pro)

**Goal**: Enable Agent Mode for autonomous task execution.

**Dependencies**: M-ChatGPT-4, Plus/Pro subscription

**Implementation**:

1. Find agent mode toggle
2. Enable agent mode
3. Submit task description
4. Observe agent execution events

**Test**: `test_chatgpt_agent_mode`

```rust
#[tokio::test]
#[ignore = "Requires Plus/Pro subscription"]
async fn test_chatgpt_agent_mode() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    assert!(
        adapter.supports(ChatFeature::AgentMode),
        "this test runs only on an account with agent mode"
    );

    // Get ChatGPT-specific interface
    let chatgpt = adapter.as_chatgpt_service();

    chatgpt.set_agent_mode(&page, true).await?;

    let stream = adapter.submit_prompt(
        &page,
        "Run this Python code with your code tool and report only what it prints: print(6 * 7 + 1000)",
        &SubmitOptions::default(),
    ).await?;

    let events: Vec<_> = stream.collect().await;

    // The task can only be answered by running the code
    let has_tool_calls = events.iter().any(|e| matches!(e, ChatStreamEvent::ToolCallStart { .. }));
    assert!(has_tool_calls, "agent mode must run the code through a tool");
    let mut text = String::new();
    for e in &events {
        match e {
            ChatStreamEvent::TextDelta { content } => text.push_str(content),
            ChatStreamEvent::TextReplace { content } => text = content.clone(),
            _ => {}
        }
    }
    assert!(text.contains("1042"), "the reply must carry the tool's output");
}
```

**Acceptance Criteria**:

- [ ] Detects agent mode availability
- [ ] Enables agent mode
- [ ] Observes tool execution events

---

### M-ChatGPT-9: Deep Research Mode (Plus/Pro)

**Goal**: Use Deep Research for comprehensive queries.

**Dependencies**: M-ChatGPT-5, Plus/Pro subscription

**Implementation**:

1. Find research mode toggle
2. Enable research mode
3. Submit research query
4. Observe research plan and progress events

**Test**: `test_chatgpt_deep_research`

```rust
#[tokio::test]
#[ignore = "Requires Plus/Pro subscription"]
async fn test_chatgpt_deep_research() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    if !adapter.supports(ChatFeature::DeepResearch) {
        println!("Deep research not available on this account");
        return;
    }

    let stream = adapter.start_deep_research(
        &page,
        "What are the latest developments in quantum computing in 2025?",
        &DeepResearchOptions::default(),
    ).await?;

    let events: Vec<_> = stream.collect().await;

    // Should see research-specific events
    let has_plan = events.iter().any(|e| matches!(e, ChatStreamEvent::ResearchPlanCreated { .. }));
    let has_sources = events.iter().any(|e| matches!(e, ChatStreamEvent::ResearchSource { .. }));

    assert!(has_plan || has_sources, "Should have research events");
}
```

**Acceptance Criteria**:

- [ ] Detects deep research availability
- [ ] Activates research mode
- [ ] Yields research plan events
- [ ] Yields source citation events

---

### M-ChatGPT-10: Chat Export

**Goal**: Export one conversation through `export_chat`.

**Dependencies**: M-ChatGPT-0

**Implementation**:

1. Open the chat by its ID
2. Scroll back until its first message is loaded, and read every turn with
   `enumerate_messages`
3. Serialize the turns in the requested `ExportFormat`; set `complete` only when
   the first message and the composer after the last turn were both reached

**Test**: `test_chatgpt_export_chat`

```rust
#[tokio::test]
async fn test_chatgpt_export_chat() {
    let adapter = ChatGptAdapter::new();
    let page = launch_authenticated("chatgpt-main").await?;

    // A chat with known content, made by this test
    let mut session = adapter.new_chat(&page).await?;
    let stream = session
        .submit("Reply with the word EXPORT-MARKER-1 and nothing else.", &SubmitOptions::default())
        .await?;
    stream.collect::<Vec<_>>().await;
    let chat_id = session
        .id()
        .expect("the first submission assigns the chat its id")
        .to_owned();

    // The session holds the page; export from outside it is refused
    let held = adapter.export_chat(&page, &chat_id, ExportFormat::Json).await;
    assert!(matches!(held, Err(ChatError::PageInUse)), "got {held:?}");
    drop(session);

    let exported = adapter.export_chat(&page, &chat_id, ExportFormat::Json).await?;

    assert_eq!(exported.chat_id, chat_id);
    assert!(exported.complete, "a two-turn chat must be read whole");
    let turns: Vec<serde_json::Value> = serde_json::from_str(&exported.content)?;
    assert_eq!(turns.len(), 2, "the prompt and the reply, and nothing from other chats");
    assert!(exported.content.contains("EXPORT-MARKER-1"));
}
```

**Acceptance Criteria**:

- [ ] Exports the requested chat only, in each `ExportFormat`
- [ ] Never opens the account data-export settings

## ChatGPT-Specific Interface

```rust
/// ChatGPT-specific service interface
#[async_trait]
impl ChatGptService for ChatGptAdapter {
    async fn set_agent_mode(&self, page: &Page, enabled: bool) -> Result<(), ChatError> {
        // Implementation...
    }

    async fn open_canvas(&self, page: &Page) -> Result<(), ChatError> {
        // Implementation...
    }

    async fn open_codex(&self, page: &Page) -> Result<(), ChatError> {
        page.goto("https://chatgpt.com/codex").await?;
        // Wait for Codex interface to load
        Ok(())
    }

    async fn list_gpts(&self, page: &Page) -> Result<Vec<GptInfo>, ChatError> {
        // Implementation...
    }

    async fn select_gpt(&self, page: &Page, gpt_id: &str) -> Result<(), ChatError> {
        page.goto(&format!("https://chatgpt.com/g/{}", gpt_id)).await?;
        Ok(())
    }
}
```

## Milestone Dependency Graph

```
M-ChatGPT-0 (Login Verification)
    │
    ├──► M-ChatGPT-1 (Chat History Listing)
    │        │
    │        └──► M-ChatGPT-2 (Load Chat Messages)
    │
    ├──► M-ChatGPT-3 (New Chat Creation)
    │        │
    │        └──► M-ChatGPT-4 (Prompt Submission)
    │                 │
    │                 ├──► M-ChatGPT-5 (Streaming Observation)
    │                 │        │
    │                 │        ├──► M-ChatGPT-8 (Agent Mode)
    │                 │        │
    │                 │        └──► M-ChatGPT-9 (Deep Research)
    │                 │
    │                 └──► M-ChatGPT-7 (Web Search Toggle)
    │
    ├──► M-ChatGPT-6 (Model Selection)
    │
    └──► M-ChatGPT-10 (Chat Export)
```

## References

- [ChatInterface-Design.md](./ChatInterface-Design.md) - Shared trait design
- [ChatGPT milestones](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) (LEGACY-M10)
- [OpenAI Platform](https://platform.openai.com/docs) - API documentation (for reference)

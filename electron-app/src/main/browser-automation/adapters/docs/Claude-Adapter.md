# Claude.ai Adapter Design Document

## Status: MUST IMPLEMENT

This document specifies the Claude.ai adapter implementation. Implementers MUST follow
this design and complete all milestones with their associated automated tests.

## Service Overview

| Property       | Value                 |
| -------------- | --------------------- |
| Service ID     | `claude`              |
| Display Name   | Claude                |
| Primary URL    | `https://claude.ai`   |
| Authentication | Email, Google SSO     |
| Guest Access   | No (requires account) |

## Supported Features

| Feature            | Supported | Tier Required | Notes                           |
| ------------------ | --------- | ------------- | ------------------------------- |
| `ExtendedThinking` | Yes       | Per account   | Model menu › Effort             |
| `DeepResearch`     | Yes       | Per account   | "+" › Research                  |
| `AgentMode`        | No        | -             | Claude Code is separate         |
| `WebSearch`        | Yes       | Free          | Integrated search results       |
| `CodeExecution`    | No        | -             | Via artifacts only              |
| `ImageGeneration`  | No        | -             | Not supported                   |
| `FileUpload`       | Yes       | Free          | Images, documents               |
| `VoiceInput`       | No        | -             | Not on web interface            |
| `Artifacts`        | Yes       | Free          | Code, documents, React, SVG     |
| `Canvas`           | No        | -             | Artifacts serve similar purpose |
| `ModelSelection`   | Yes       | Pro/Max       | Opus, Sonnet, Haiku             |
| `ChatHistory`      | Yes       | Free          | Conversation sidebar            |
| `ChatExport`       | Yes       | Free          | Conversation read from page     |
| `ChatSharing`      | Yes       | Free          | Share conversation link         |
| `McpIntegration`   | Yes       | Pro/Max       | Connect external services       |

## Unique Features

### Extended Thinking

Claude's extended thinking is a distinct feature that:

- Shows reasoning chain in expandable "Thinking" section
- Its depth is the "Effort" submenu of the model menu: Low, Medium, High,
  Extra, Max. `set_extended_thinking` maps `Instant` to Low, `Think` to High,
  `XThink` to Extra and `DeepThink` to Max, leaving the model as chosen. The
  web UI has no token budget. The observed controls are in
  `electron-app/src/main/browser-automation/adapters/docs/Claude.design.md`,
  "Live UI state"
- Claude 4 models return summarized thinking by default
- Claude 3.7 Sonnet returns full thinking output
- Streams `thinking_delta` events separately from `text_delta`

### Artifacts

Artifacts are self-contained content pieces rendered in a side panel:

- **Code**: Syntax-highlighted, with language detection
- **Documents**: Markdown rendered documents
- **HTML**: Interactive HTML/CSS/JS previews
- **SVG**: Rendered vector graphics
- **Mermaid**: Rendered diagrams
- **React**: Live React component preview

### Projects

Pro/Max users can organize conversations into Projects:

- Group related conversations
- Share context across conversations
- Attach files to projects

### MCP Integration

Pro/Max users can connect external services via MCP:

- Asana, Google Calendar, Slack, etc.
- Custom MCP servers
- Artifacts can interact with MCP servers

## Selectors

### Core Selectors

```rust
impl ClaudeAdapter {
    fn input_selector(&self) -> Selector {
        Selector::new("[data-testid=\"prompt-textarea\"]")
            .with_fallback("div[contenteditable=\"true\"]")
            .with_fallback(".ProseMirror")
            .with_description("Main prompt input (contenteditable)")
    }

    fn submit_selector(&self) -> Selector {
        Selector::new("[data-testid=\"send-button\"]")
            .with_fallback("button[aria-label=\"Send\"]")
            .with_fallback("button:has-text(\"Send\")")
            .with_description("Send message button")
    }

    fn stop_selector(&self) -> Option<Selector> {
        Some(
            Selector::new("[data-testid=\"stop-button\"]")
                .with_fallback("button[aria-label=\"Stop\"]")
                .with_description("Stop generation button")
        )
    }

    fn response_container_selector(&self) -> Selector {
        Selector::new("[data-message-role=\"assistant\"]")
            .with_fallback("[data-testid=\"assistant-message\"]")
            .with_description("Assistant message container")
    }

    fn message_selector(&self, role: MessageRole) -> Selector {
        match role {
            MessageRole::User => Selector::new("[data-message-role=\"user\"]")
                .with_fallback("[data-testid=\"user-message\"]"),
            MessageRole::Assistant => Selector::new("[data-message-role=\"assistant\"]")
                .with_fallback("[data-testid=\"assistant-message\"]"),
            MessageRole::System => Selector::new("[data-message-role=\"system\"]"),
        }
    }

    fn streaming_indicator_selector(&self) -> Option<Selector> {
        Some(
            Selector::new("[data-testid=\"stop-button\"]")
                .with_fallback("[data-streaming=\"true\"]")
                .with_description("Streaming indicator")
        )
    }
}
```

### Authentication Selectors

```rust
// Logged-in detection
const LOGGED_IN_SELECTORS: &[&str] = &[
    "[data-testid=\"user-menu\"]",
    ".user-avatar",
    "[data-testid=\"account-menu\"]",
];

// Logged-out detection (login page)
const LOGGED_OUT_SELECTORS: &[&str] = &[
    "[data-testid=\"login-with-google\"]",
    "[data-testid=\"email\"]",
    "[data-testid=\"continue\"]",
];

// Profile/Settings access
const SETTINGS_URL: &str = "https://claude.ai/settings";
const USAGE_URL: &str = "https://claude.ai/settings/usage";
```

### History Selectors

```rust
fn sidebar_selector(&self) -> Selector {
    Selector::new("[data-testid=\"conversation-list\"]")
        .with_fallback(".conversation-sidebar")
        .with_fallback("nav.conversation-list")
        .with_description("Conversation history sidebar")
}

fn chat_item_selector(&self) -> Selector {
    Selector::new("[data-testid=\"conversation-item\"]")
        .with_fallback("a[href^=\"/chat/\"]")
        .with_description("Individual conversation item")
}

fn new_chat_selector(&self) -> Selector {
    Selector::new("[data-testid=\"new-chat-button\"]")
        .with_fallback("a[href=\"/new\"]")
        .with_fallback("button:has-text(\"New chat\")")
        .with_description("New chat button")
}
```

### Extended Thinking Selectors

```rust
// Model menu ("Model: Opus 5.5 Medium") with its "Effort" submenu
const MODEL_MENU: &str = "[data-testid=\"model-selector-dropdown\"]";
const EFFORT_SUBMENU: &str = "[role=\"menuitem\"]:has-text(\"Effort\")";

// Research: composer "+" › "Research"
const ADD_MENU: &str = "[data-testid=\"chat-input-attach\"]";
const RESEARCH_ITEM: &str = "[data-testid=\"add-menu-research\"]";

const THINKING_CONTENT: &str = "[data-testid=\"thinking-content\"]";

// Thinking is often shown as expandable section
const THINKING_EXPAND_BUTTON: &str = "button:has-text(\"Thinking\")";
const THINKING_CONTAINER: &str = ".thinking-container";
```

### Artifact Selectors

```rust
// Artifact panel
const ARTIFACT_PANEL: &str = "[data-testid=\"artifact-panel\"]";
const ARTIFACT_CONTAINER: &str = "[data-testid=\"artifact-container\"]";
const ARTIFACT_CONTENT: &str = "[data-testid=\"artifact-content\"]";

// Artifact controls
const ARTIFACT_RUN_BUTTON: &str = "[data-testid=\"artifact-run\"]";
const ARTIFACT_COPY_BUTTON: &str = "[data-testid=\"artifact-copy\"]";
const ARTIFACT_DOWNLOAD_BUTTON: &str = "[data-testid=\"artifact-download\"]";
```

### Feature Selectors

```rust
// Model selection
const MODEL_SELECTOR: &str = "[data-testid=\"model-selector\"]";
const MODEL_OPTION_OPUS: &str = "[data-testid=\"model-option-opus\"]";
const MODEL_OPTION_SONNET: &str = "[data-testid=\"model-option-sonnet\"]";
const MODEL_OPTION_HAIKU: &str = "[data-testid=\"model-option-haiku\"]";

// File upload
const UPLOAD_BUTTON: &str = "[data-testid=\"upload-button\"]";
const FILE_INPUT: &str = "input[type=\"file\"]";

// Projects
const PROJECT_SELECTOR: &str = "[data-testid=\"project-selector\"]";
const PROJECT_LIST: &str = "[data-testid=\"project-list\"]";
```

## URL Patterns

| Pattern                                  | Description                     |
| ---------------------------------------- | ------------------------------- |
| `https://claude.ai/`                     | Redirect to `/new` or last chat |
| `https://claude.ai/new`                  | New conversation                |
| `https://claude.ai/chat/{uuid}`          | Existing conversation           |
| `https://claude.ai/login`                | Login page                      |
| `https://claude.ai/settings`             | Settings page                   |
| `https://claude.ai/settings/usage`       | Usage statistics                |
| `https://claude.ai/settings/privacy`     | Privacy/export settings         |
| `https://claude.ai/project/{project-id}` | Project view                    |

## Implementation Milestones

### M-Claude-0: Login Verification

**Goal**: Verify that the browser profile is authenticated to Claude.ai.

**Dependencies**: M0.L (Manual Login Setup)

**Implementation**:

1. Navigate to `https://claude.ai/settings`
2. Wait for page load (max 10s)
3. If redirected to `/login`, return `NotAuthenticated`
4. Check for logged-in indicators (user menu)

**Tests**: `test_claude_login_verification`, `test_claude_login_verification_signed_out`

```rust
#[tokio::test]
async fn test_claude_login_verification() {
    let profile_path = test_profile_path("claude-main");
    let adapter = ClaudeAdapter::new();

    let page = launch_with_profile(&profile_path).await?;

    // `claude-main` is a profile signed in to the service; without it the test
    // cannot run and fails, it does not pass.
    let status = adapter.verify_login(&page).await?;
    assert!(
        matches!(status, LoginStatus::Authenticated { .. }),
        "a signed-in profile must verify as authenticated, got {status:?}"
    );
}

#[tokio::test]
async fn test_claude_login_verification_signed_out() {
    let empty_profile = tempfile::tempdir()?;
    let adapter = ClaudeAdapter::new();

    let page = launch_with_profile(empty_profile.path()).await?;
    let result = adapter.verify_login(&page).await;

    assert!(
        matches!(result, Err(ChatError::NotAuthenticated)),
        "a profile with no session must verify as not authenticated, got {result:?}"
    );
}
```

**Acceptance Criteria**:

- [ ] Detects authenticated state correctly
- [ ] Detects unauthenticated state (redirect to login)
- [ ] Timeout after 10s if page doesn't load

---

### M-Claude-1: Chat History Listing

**Goal**: List available conversations from the sidebar.

**Dependencies**: M-Claude-0

**Implementation**:

1. Navigate to `https://claude.ai/new`
2. Wait for sidebar to load
3. Query all conversation items
4. Extract conversation ID, title from each item

**Test**: `test_claude_list_chats`

```rust
#[tokio::test]
async fn test_claude_list_chats() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    let chats = adapter.list_chats(&page, &ListChatsOptions::default()).await?;

    for chat in &chats {
        assert!(!chat.id.is_empty());
        assert!(chat.url.as_ref().map(|u| u.contains("/chat/")).unwrap_or(false));
        println!("Chat: {} - {:?}", chat.id, chat.title);
    }
}
```

**Acceptance Criteria**:

- [ ] Returns list of conversations
- [ ] Extracts conversation UUID from URL
- [ ] Extracts conversation title

---

### M-Claude-2: Load Chat Messages

**Goal**: Load and enumerate messages from a specific conversation.

**Dependencies**: M-Claude-1

**Implementation**:

1. Navigate to `https://claude.ai/chat/{uuid}`
2. Wait for messages to load
3. Query all message containers
4. Extract role, content, and any artifacts

**Test**: `test_claude_load_chat_messages`

```rust
#[tokio::test]
async fn test_claude_load_chat_messages() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    let chats = adapter.list_chats(&page, &ListChatsOptions { limit: Some(1), ..Default::default() }).await?;
    let chat = chats.first().expect("Need at least one chat");

    let session = adapter.load_chat(&page, &chat.id).await?;
    let messages = session.messages();

    assert!(messages.len() >= 2);
    assert!(messages.iter().any(|m| m.role == MessageRole::User));
    assert!(messages.iter().any(|m| m.role == MessageRole::Assistant));
}
```

**Acceptance Criteria**:

- [ ] Navigates to conversation
- [ ] Extracts all messages
- [ ] Correctly identifies roles
- [ ] Detects artifacts in messages

---

### M-Claude-3: New Chat Creation

**Goal**: Create a new conversation.

**Dependencies**: M-Claude-0

**Implementation**:

1. Click new chat button or navigate to `/new`
2. Verify input is ready

**Test**: `test_claude_new_chat`

```rust
#[tokio::test]
async fn test_claude_new_chat() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    let session = adapter.new_chat(&page).await?;

    assert!(session.messages().is_empty());
}
```

**Acceptance Criteria**:

- [ ] Creates new conversation
- [ ] Input is ready for typing

---

### M-Claude-4: Prompt Submission (Non-Streaming)

**Goal**: Submit a prompt and wait for complete response.

**Dependencies**: M-Claude-3

**Implementation**:

1. Type prompt into input (contenteditable)
2. Click send button
3. Wait for response completion
4. Extract response text

**Test**: `test_claude_submit_prompt`

```rust
#[tokio::test]
async fn test_claude_submit_prompt() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    adapter.new_chat(&page).await?;

    let response = adapter.submit_and_wait(
        &page,
        "What is 2 + 2? Reply with just the number.",
        &SubmitOptions::default(),
    ).await?;

    assert!(!response.content.is_empty());
    assert!(response.content.contains("4"));
}
```

**Acceptance Criteria**:

- [ ] Types into contenteditable input
- [ ] Submits successfully
- [ ] Waits for completion
- [ ] Extracts response

---

### M-Claude-5: Streaming Observation

**Goal**: Observe streaming response events.

**Dependencies**: M-Claude-4

**Implementation**:

1. Set up DOM observer
2. Submit prompt
3. Yield stream events
4. Detect completion

**Test**: `test_claude_streaming`

```rust
#[tokio::test]
async fn test_claude_streaming() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    adapter.new_chat(&page).await?;

    let stream = adapter.submit_prompt(
        &page,
        "Count from 1 to 5.",
        &SubmitOptions::default(),
    ).await?;

    let events: Vec<_> = stream.collect().await;

    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::Started { .. })));
    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::Completed { .. })));
    assert!(events.iter().filter(|e| matches!(e, ChatStreamEvent::TextDelta { .. })).count() > 1);
}
```

**Acceptance Criteria**:

- [ ] Yields Started event
- [ ] Yields TextDelta events
- [ ] Yields Completed event
- [ ] Passes the [streaming contract suite](ChatInterface-Design.md#testing-strategy)

---

### M-Claude-6: Model Selection

**Goal**: Change the active model.

**Dependencies**: M-Claude-0

**Test**: `test_claude_model_selection`

```rust
#[tokio::test]
async fn test_claude_model_selection() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    // Check available models (depends on subscription)
    let models = adapter.available_models();

    if models.len() > 1 {
        let target = &models[0];
        adapter.select_model(&page, &target.id).await?;
        let current = adapter.current_model(&page).await?;
        assert_eq!(current, Some(target.id.clone()));
    }
}
```

**Acceptance Criteria**:

- [ ] Opens model selector
- [ ] Lists available models
- [ ] Selects specified model

---

### M-Claude-7: Extended Thinking (Pro/Max)

**Goal**: Enable extended thinking and observe thinking events.

**Dependencies**: M-Claude-5, Pro/Max subscription

**Implementation**:

1. Set the thinking level (Effort in the model menu)
2. Submit prompt
3. Observe ThinkingDelta events

**Test**: `test_claude_extended_thinking`

```rust
#[tokio::test]
#[ignore = "Requires Pro/Max subscription"]
async fn test_claude_extended_thinking() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    assert!(adapter.supports(ChatFeature::ExtendedThinking));

    let claude = adapter.as_claude_service();

    adapter.set_extended_thinking(&page, ThinkingLevel::XThink).await?;
    assert_eq!(claude.current_effort(&page).await?, "Extra");
    adapter.set_extended_thinking(&page, ThinkingLevel::DeepThink).await?;
    assert_eq!(claude.current_effort(&page).await?, "Max");

    adapter.new_chat(&page).await?;

    let stream = adapter.submit_prompt(
        &page,
        "What is the square root of 144? Think through this step by step.",
        &SubmitOptions::default(),
    ).await?;

    let events: Vec<_> = stream.collect().await;

    // Should have thinking events
    let has_thinking = events.iter().any(|e| matches!(e, ChatStreamEvent::ThinkingDelta { .. }));
    assert!(has_thinking, "Should have thinking events");

    // Get thinking content
    let thinking = claude.get_thinking_content(&page).await?;
    assert!(thinking.is_some(), "Should have thinking content");
}
```

**Acceptance Criteria**:

- [ ] Detects extended thinking availability
- [ ] Each thinking level selects its Effort level, read back from the model menu
- [ ] Yields ThinkingDelta events
- [ ] Extracts thinking content

---

### M-Claude-8: Artifact Detection

**Goal**: Detect and list artifacts in responses.

**Dependencies**: M-Claude-4

**Implementation**:

1. Submit prompt that generates artifact
2. Detect artifact in response
3. List artifact details

**Test**: `test_claude_artifact_detection`

```rust
#[tokio::test]
async fn test_claude_artifact_detection() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    let claude = adapter.as_claude_service();

    adapter.new_chat(&page).await?;

    // Submit prompt that should generate code artifact
    let response = adapter.submit_and_wait(
        &page,
        "Write a Python function that calculates factorial. Put it in an artifact.",
        &SubmitOptions::default(),
    ).await?;

    // Check for artifacts
    let artifacts = claude.list_artifacts(&page).await?;

    // The prompt asks for an artifact by name; a reply without one is a failure
    assert!(!artifacts.is_empty(), "an explicit artifact request must produce an artifact");
    let artifact = &artifacts[0];
    assert!(matches!(artifact.artifact_type, ArtifactType::Code { .. }));

    claude.open_artifact(&page, &artifact.id).await?;
    assert!(page.locator(ARTIFACT_PANEL).is_visible().await?, "the panel shows the artifact");

    let missing = claude.open_artifact(&page, "no-such-artifact").await;
    assert!(matches!(missing, Err(ChatError::ElementNotFound { .. })), "got {missing:?}");

    // A Python artifact has no preview to run
    let run = claude.run_artifact(&page, &artifact.id).await;
    assert!(matches!(run, Err(ChatError::InvalidParameter(_))), "got {run:?}");
}
```

**Acceptance Criteria**:

- [ ] Detects artifact creation
- [ ] Extracts artifact type
- [ ] Extracts artifact content
- [ ] Opens a listed artifact in the side panel
- [ ] Refuses an unknown artifact id and running an artifact with no preview

---

### M-Claude-9: Artifact Streaming

**Goal**: Observe artifact creation events during streaming.

**Dependencies**: M-Claude-5, M-Claude-8

**Test**: `test_claude_artifact_streaming`

```rust
#[tokio::test]
async fn test_claude_artifact_streaming() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    adapter.new_chat(&page).await?;

    let stream = adapter.submit_prompt(
        &page,
        "Create an HTML page with a button that says 'Click me'. Put it in an artifact.",
        &SubmitOptions::default(),
    ).await?;

    let events: Vec<_> = stream.collect().await;

    // The prompt asks for an artifact, so the stream must carry one
    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::ArtifactStart { .. })));
    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::ArtifactDelta { .. })));
    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::ArtifactEnd { .. })));

    // The HTML artifact has a preview: running it shows the button
    let claude = adapter.as_claude_service();
    let artifacts = claude.list_artifacts(&page).await?;
    let html = artifacts
        .iter()
        .find(|a| matches!(a.artifact_type, ArtifactType::Html))
        .expect("the HTML artifact is listed");
    claude.run_artifact(&page, &html.id).await?;
    let preview = page.locator(ARTIFACT_CONTENT).text_content().await?;
    assert!(preview.contains("Click me"), "the preview runs the page, got {preview:?}");
}
```

**Acceptance Criteria**:

- [ ] Yields ArtifactStart event
- [ ] Yields ArtifactDelta events
- [ ] Yields ArtifactEnd event
- [ ] Runs the HTML artifact's preview

---

### M-Claude-10: Projects (Pro/Max)

**Goal**: List and select projects.

**Dependencies**: M-Claude-0, Pro/Max subscription

**Test**: `test_claude_projects`

```rust
#[tokio::test]
#[ignore = "Requires Pro/Max subscription"]
async fn test_claude_projects() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    let claude = adapter.as_claude_service();

    // The test account holds a project named `ah-test-project`
    let projects = claude.list_projects(&page).await?;
    let project = projects
        .iter()
        .find(|p| p.name == "ah-test-project")
        .expect("the test account's project is listed");

    claude.select_project(&page, &project.id).await?;
    assert!(page.url().contains(&format!("/project/{}", project.id)));

    let missing = claude.select_project(&page, "no-such-project").await;
    assert!(matches!(missing, Err(ChatError::ElementNotFound { .. })), "got {missing:?}");
}
```

**Acceptance Criteria**:

- [ ] Lists available projects
- [ ] Selects project
- [ ] Verifies project context applied

---

### M-Claude-11: Chat Export

**Goal**: Export one conversation through `export_chat`.

**Dependencies**: M-Claude-0

**Implementation**: as M-ChatGPT-10: open the chat, read every turn back to the
first message, and serialize them; artifacts are exported with the turn that
produced them.

**Test**: `test_claude_export_chat`

```rust
#[tokio::test]
async fn test_claude_export_chat() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    let mut session = adapter.new_chat(&page).await?;
    let stream = session
        .submit("Reply with the word EXPORT-MARKER-2 and nothing else.", &SubmitOptions::default())
        .await?;
    stream.collect::<Vec<_>>().await;
    let chat_id = session
        .id()
        .expect("the first submission assigns the chat its id")
        .to_owned();

    // The session holds the page; export from outside it is refused
    let held = adapter.export_chat(&page, &chat_id, ExportFormat::Markdown).await;
    assert!(matches!(held, Err(ChatError::PageInUse)), "got {held:?}");
    drop(session);

    let exported = adapter.export_chat(&page, &chat_id, ExportFormat::Markdown).await?;

    assert_eq!(exported.chat_id, chat_id);
    assert!(exported.complete, "a two-turn chat must be read whole");
    assert!(exported.content.contains("EXPORT-MARKER-2"));
}
```

**Acceptance Criteria**:

- [ ] Exports the requested chat only, in each `ExportFormat`
- [ ] Never opens the account data-export settings

---

### M-Claude-12: MCP Status (Pro/Max)

**Goal**: Read the account's connectors and their connection state.

**Dependencies**: M-Claude-0, Pro/Max subscription

**Test**: `test_claude_mcp_status`

```rust
#[tokio::test]
#[ignore = "Requires Pro/Max subscription"]
async fn test_claude_mcp_status() {
    let adapter = ClaudeAdapter::new();
    let page = launch_authenticated("claude-main").await?;

    let claude = adapter.as_claude_service();

    // The test account has a custom connector named `ah-test-connector`
    let servers = claude.mcp_status(&page).await?;
    assert!(
        servers.iter().any(|s| s.name == "ah-test-connector"),
        "the test account's connector is listed, got {servers:?}"
    );
}
```

**Acceptance Criteria**:

- [ ] Lists each connector of the account with its connection state
- [ ] Returns `FeatureNotSupported(McpIntegration)` for an account without connectors

## Claude-Specific Interface

`ClaudeAdapter` implements `ClaudeService`
([ChatInterface-Design.md § 5](./ChatInterface-Design.md#5-service-specific-interfaces)).
Each operation follows the rule of
[ChatInterface-Design.md § Error Handling](./ChatInterface-Design.md#error-handling):

| Operation              | Does                                                                                       | Fails with                                                                     |
| ---------------------- | ------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------ |
| `current_effort`       | Reads the Effort level from the model menu's label ("Model: Opus 5.5 Max")                 | `ElementNotFound` when the page shows no model menu                            |
| `get_thinking_content` | Expands the last response's thinking section and returns its text                          | `Ok(None)` only when the last response has no thinking section                 |
| `list_artifacts`       | Returns every artifact of the open chat, with its id, type and title                       | `Ok(vec![])` only when the open chat has no artifact                           |
| `open_artifact`        | Opens the side panel on the artifact, and returns once the panel shows it                  | `ElementNotFound` when the open chat has no artifact with that id              |
| `run_artifact`         | Opens the artifact and starts its preview, and returns once the preview runs               | `ElementNotFound` as above; `InvalidParameter` for an artifact with no preview |
| `list_projects`        | Returns the account's projects, each with its id and name, as the projects page lists them | `Ok(vec![])` only when that page lists none                                    |
| `select_project`       | Opens the project (`/project/{project-id}`), and returns once the page shows it            | `ElementNotFound` when the account has no project with that id                 |
| `mcp_status`           | Returns each connector the account's settings list, with its name and connection state     | `FeatureNotSupported(McpIntegration)` for an account without connectors        |

A selector the operation needs that matches nothing is `ElementNotFound`, never
an empty result.

## Milestone Dependency Graph

```
M-Claude-0 (Login Verification)
    │
    ├──► M-Claude-1 (Chat History Listing)
    │        │
    │        └──► M-Claude-2 (Load Chat Messages)
    │
    ├──► M-Claude-3 (New Chat Creation)
    │        │
    │        └──► M-Claude-4 (Prompt Submission)
    │                 │
    │                 ├──► M-Claude-5 (Streaming)
    │                 │        │
    │                 │        ├──► M-Claude-7 (Extended Thinking)
    │                 │        │
    │                 │        └──► M-Claude-9 (Artifact Streaming)
    │                 │
    │                 └──► M-Claude-8 (Artifact Detection)
    │
    ├──► M-Claude-6 (Model Selection)
    │
    ├──► M-Claude-10 (Projects)
    │
    ├──► M-Claude-11 (Chat Export)
    │
    └──► M-Claude-12 (MCP Status)
```

## References

- [ChatInterface-Design.md](./ChatInterface-Design.md) - Shared trait design
- [Claude-Code-Web.status.md](../../../../../../docs/archive/milestone-status/Cloud-Providers/Claude-Code-Web.md) - Status tracking
- [Claude Documentation](https://docs.claude.com) - Official documentation
- [Extended Thinking](https://docs.claude.com/en/docs/build-with-claude/extended-thinking) - Thinking mode docs

# Gemini Adapter Design Document

## Status: MUST IMPLEMENT

This document specifies the Google Gemini adapter implementation.

## Service Overview

| Property       | Value                               |
| -------------- | ----------------------------------- |
| Service ID     | `gemini`                            |
| Display Name   | Google Gemini                       |
| Primary URL    | `https://gemini.google.com`         |
| Authentication | Google Account                      |
| Guest Access   | Limited (sign-in prompt in sidebar) |

## Supported Features

| Feature                | Supported | Tier Required | Notes                           |
| ---------------------- | --------- | ------------- | ------------------------------- |
| `ExtendedThinking`     | Yes       | Per account   | Deeper analysis + Thinking High |
| `DeepResearch`         | Yes       | Per account   | Plan, then "Start research"     |
| `AgentMode`            | No        | -             | Not a native feature            |
| `WebSearch`            | Yes       | Free          | Integrated search               |
| `CodeExecution`        | Yes       | Free          | Code execution sandbox          |
| `ImageGeneration`      | Yes       | Free          | Imagen integration              |
| `FileUpload`           | Yes       | Free          | Images, documents               |
| `VoiceInput`           | Yes       | Free          | Microphone button               |
| `Artifacts`            | No        | -             | Not supported                   |
| `Canvas`               | Yes       | Advanced      | Collaborative canvas            |
| `ModelSelection`       | Yes       | Free          | Mode picker and Thinking level  |
| `ChatHistory`          | Yes       | Free          | Requires sign-in                |
| `ChatExport`           | No        | -             | Not directly supported          |
| `ChatSharing`          | Yes       | Free          | Share conversation              |
| `ExternalIntegrations` | Yes       | Advanced      | Google Workspace                |

## Unique Features

### Deep Research

Gemini's Deep Research is a standout feature:

- Creates multi-step research plan
- Shows thinking panel with progress
- Streams questions and answers iteratively
- Provides source citations
- Can run in background mode

### Gems

Custom personas/assistants:

- Pre-configured for specific tasks
- User can create custom Gems
- Available in sidebar

### Google Workspace Integration

Connect to Google services:

- Gmail
- Google Drive
- Google Calendar
- Google Docs

### Modes and thinking level

The mode picker offers Auto, Everyday help, Deeper analysis and Code & complex
work, and a "Thinking level" submenu with Low, Medium and High. Deep Think is
not offered. `set_extended_thinking` maps `Instant` to Thinking level Low,
`Think` to Medium, `XThink` to High, and `DeepThink` to Deeper analysis (Code &
complex work when Deeper analysis is absent) with Thinking level High, reporting
the substitution. Deep research is reached through "Upload & tools"
› "More tools" › "Deep research"; after the submit Gemini proposes a plan and
waits for "Start research", which the adapter presses. Which modes an account
offers is recorded per profile (`specs/Agent-Browsers/Agent-Browser-Profiles.md`,
"Account capabilities"). The observed controls are in
`electron-app/src/main/browser-automation/adapters/docs/Gemini.design.md`,
"Live UI state".

## Selectors

### Core Selectors

```rust
impl GeminiAdapter {
    fn input_selector(&self) -> Selector {
        Selector::new("div[role=\"textbox\"][aria-label=\"Enter a prompt here\"]")
            .with_fallback("[contenteditable=\"true\"]")
            .with_description("Main prompt input")
    }

    fn submit_selector(&self) -> Selector {
        Selector::new("button[aria-label=\"Send message\"]")
            .with_fallback("button:has-text(\"send\")")
            .with_description("Send message button")
    }

    fn stop_selector(&self) -> Option<Selector> {
        Some(Selector::new("button[aria-label=\"Stop\"]"))
    }

    fn response_container_selector(&self) -> Selector {
        Selector::new("[data-message-role=\"model\"]")
            .with_fallback(".model-response")
            .with_description("Model response container")
    }
}
```

### Authentication Selectors

```rust
const LOGGED_IN_SELECTORS: &[&str] = &[
    "img[alt*=\"Google Account\"]",
    "[data-ogsr-up]", // Google account indicator
];

const LOGGED_OUT_SELECTORS: &[&str] = &[
    "a[href*=\"ServiceLogin\"]",
    "button:has-text(\"Sign in\")",
];
```

### Feature Selectors

```rust
// Mode picker
const MODE_PICKER: &str = "[data-test-id=\"bard-mode-menu-button\"]";
const MODE_ROW: &str = "gem-menu-item[role=\"menuitemradio\"][data-mode-id]";
const THINKING_LEVEL_MENU: &str = "gem-menu-item[value=\"thinking_level\"]";

// Deep Research: "Upload & tools" › "More tools" › "Deep research"
const TOOLS_BUTTON: &str = "button[aria-label=\"Upload & tools\"]";
const MORE_TOOLS_ITEM: &str = "[role=\"menuitem\"]:has-text(\"More tools\")";
const DEEP_RESEARCH_ITEM: &str = "[role=\"menuitemcheckbox\"]:has-text(\"Deep research\")";
const START_RESEARCH_BUTTON: &str = "button:has-text(\"Start research\")";
const RESEARCH_PLAN_CONTAINER: &str = "[data-testid=\"research-plan\"]";
const RESEARCH_STEP: &str = "[data-testid=\"research-step\"]";
const THINKING_PANEL: &str = "[data-testid=\"thinking-panel\"]";

// Gems
const GEMS_BUTTON: &str = "button[aria-label=\"Gems\"]";
const GEM_LIST: &str = "[data-testid=\"gem-list\"]";

// Upload
const UPLOAD_BUTTON: &str = "button[aria-label=\"Open upload file menu\"]";
const MICROPHONE_BUTTON: &str = "button[aria-label=\"Microphone\"]";
```

## URL Patterns

| Pattern                                  | Description           |
| ---------------------------------------- | --------------------- |
| `https://gemini.google.com/app`          | Main app / New chat   |
| `https://gemini.google.com/app/{id}`     | Existing conversation |
| `https://gemini.google.com/app/download` | Download page         |

## Implementation Milestones

### M-Gemini-0: Login Verification

**Dependencies**: M0.L

```rust
#[tokio::test]
async fn test_gemini_login_verification() {
    let adapter = GeminiAdapter::new();
    let page = launch_with_profile("gemini-main").await?;

    // `gemini-main` is a profile signed in to the service; without it the test
    // cannot run and fails, it does not pass.
    let status = adapter.verify_login(&page).await?;
    assert!(
        matches!(status, LoginStatus::Authenticated { .. }),
        "a signed-in profile must verify as authenticated, got {status:?}"
    );
}
```

---

### M-Gemini-1: Chat History Listing

**Dependencies**: M-Gemini-0

```rust
#[tokio::test]
async fn test_gemini_list_chats() {
    let adapter = GeminiAdapter::new();
    let page = launch_authenticated("gemini-main").await?;

    let chats = adapter.list_chats(&page, &Default::default()).await?;
    // Verify chat summaries
}
```

---

### M-Gemini-2: Load Chat Messages

**Dependencies**: M-Gemini-1

```rust
#[tokio::test]
async fn test_gemini_load_chat_messages() {
    let adapter = GeminiAdapter::new();
    let page = launch_authenticated("gemini-main").await?;

    let chats = adapter.list_chats(&page, &ListChatsOptions { limit: Some(1), ..Default::default() }).await?;
    if let Some(chat) = chats.first() {
        let session = adapter.load_chat(&page, &chat.id).await?;
        assert!(!session.messages().is_empty());
    }
}
```

---

### M-Gemini-3: New Chat Creation

**Dependencies**: M-Gemini-0

```rust
#[tokio::test]
async fn test_gemini_new_chat() {
    let adapter = GeminiAdapter::new();
    let page = launch_authenticated("gemini-main").await?;

    let session = adapter.new_chat(&page).await?;
    assert!(session.messages().is_empty());
}
```

---

### M-Gemini-4: Prompt Submission

**Dependencies**: M-Gemini-3

```rust
#[tokio::test]
async fn test_gemini_submit_prompt() {
    let adapter = GeminiAdapter::new();
    let page = launch_authenticated("gemini-main").await?;

    adapter.new_chat(&page).await?;
    let response = adapter.submit_and_wait(&page, "What is 2+2?", &Default::default()).await?;
    assert!(response.content.contains("4"));
}
```

---

### M-Gemini-5: Streaming Observation

**Dependencies**: M-Gemini-4

```rust
#[tokio::test]
async fn test_gemini_streaming() {
    let adapter = GeminiAdapter::new();
    let page = launch_authenticated("gemini-main").await?;

    adapter.new_chat(&page).await?;
    let stream = adapter.submit_prompt(&page, "Count 1 to 5", &Default::default()).await?;
    let events: Vec<_> = stream.collect().await;

    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::Started { .. })));
    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::Completed { .. })));
}
```

**Acceptance Criteria**:

- [ ] Passes the [streaming contract suite](ChatInterface-Design.md#testing-strategy)

---

### M-Gemini-6: Quality Mode Selection

**Dependencies**: M-Gemini-0

```rust
#[tokio::test]
async fn test_gemini_quality_mode() {
    let adapter = GeminiAdapter::new();
    let page = launch_authenticated("gemini-main").await?;

    let gemini = adapter.as_gemini_service();
    gemini.set_quality_mode(&page, GeminiMode::DeeperAnalysis).await?;

    // The picker shows the chosen row checked
    page.locator(MODE_PICKER).click().await?;
    let row = page.locator(MODE_ROW).filter_has_text("Deeper analysis");
    assert_eq!(row.get_attribute("aria-checked").await?.as_deref(), Some("true"));
}
```

---

### M-Gemini-7: Deep Research (Advanced)

**Dependencies**: M-Gemini-5, Advanced subscription

```rust
#[tokio::test]
#[ignore = "Requires Advanced subscription"]
async fn test_gemini_deep_research() {
    let adapter = GeminiAdapter::new();
    let page = launch_authenticated("gemini-main").await?;

    assert!(adapter.supports(ChatFeature::DeepResearch));

    let stream = adapter.start_deep_research(
        &page,
        "Latest developments in quantum computing 2025",
        &Default::default(),
    ).await?;

    let events: Vec<_> = stream.collect().await;

    // The plan is the one Gemini showed, the research ran, and a report came back
    let plan = events.iter().find_map(|e| match e {
        ChatStreamEvent::ResearchPlanCreated { steps, .. } => Some(steps.clone()),
        _ => None,
    }).expect("no research plan");
    let shown = page.locator(RESEARCH_PLAN_CONTAINER).text_content().await?;
    assert!(plan.iter().all(|s| shown.contains(&s.description)), "plan not read from the page");
    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::ResearchSource { .. })));
    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::Completed { .. })));
    // collect_text: the last TextReplace followed by the TextDeltas after it
    assert!(!collect_text(&events).trim().is_empty(), "no report");
}
```

---

### M-Gemini-8: Gems

**Dependencies**: M-Gemini-0

```rust
#[tokio::test]
async fn test_gemini_gems() {
    let adapter = GeminiAdapter::new();
    let page = launch_authenticated("gemini-main").await?;

    let gemini = adapter.as_gemini_service();

    // The test account holds a Gem named `ah-test-gem`
    let gems = gemini.list_gems(&page).await?;
    let gem = gems
        .iter()
        .find(|g| g.name == "ah-test-gem")
        .expect("the test account's Gem is listed");

    gemini.select_gem(&page, &gem.id).await?;
    assert!(page.get_by_text(&gem.name).is_visible().await?);

    let missing = gemini.select_gem(&page, "no-such-gem").await;
    assert!(matches!(missing, Err(ChatError::ElementNotFound { .. })), "got {missing:?}");
}
```

---

### M-Gemini-9: Google Workspace Integration (Advanced)

**Dependencies**: M-Gemini-0, Advanced subscription

```rust
#[tokio::test]
#[ignore = "Requires Advanced subscription and Workspace setup"]
async fn test_gemini_workspace_integration() {
    let adapter = GeminiAdapter::new();
    let page = launch_authenticated("gemini-main").await?;

    let gemini = adapter.as_gemini_service();
    gemini.connect_workspace(&page, &[GoogleService::Gmail, GoogleService::Drive]).await?;
}
```

## Gemini-Specific Interface

`GeminiAdapter` overrides `ChatInterface::start_deep_research`, the entry point
callers reach through `dyn ChatInterface` (M-Gemini-7). It runs the same
research as `start_deep_research_extended`, which only adds Gemini's own
options.

`GeminiAdapter` implements `GeminiService`
([ChatInterface-Design.md § 5](./ChatInterface-Design.md#5-service-specific-interfaces)).
Each operation follows the rule of
[ChatInterface-Design.md § Error Handling](./ChatInterface-Design.md#error-handling):

| Operation                      | Does                                                                                                                                              | Fails with                                                                                                                                          |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `start_deep_research_extended` | Runs Deep research as § Modes and thinking level describes, with `options` applied, and streams the plan Gemini shows, its sources and the report | `FeatureNotSupported(DeepResearch)` when "More tools" offers no "Deep research"                                                                     |
| `list_gems`                    | Returns every Gem the Gems panel lists, each with its id and name                                                                                 | `Ok(vec![])` only when the panel lists none                                                                                                         |
| `select_gem`                   | Opens a chat with the Gem, and returns once the page shows it                                                                                     | `ElementNotFound` when the account has no Gem with that id                                                                                          |
| `connect_workspace`            | Turns on each requested service in the account's Workspace settings, and returns once the settings show each one connected                        | `FeatureNotSupported(ExternalIntegrations)` for an account without them; `ElementNotFound` when the settings show no toggle for a requested service |
| `set_quality_mode`             | Chooses the mode picker's row for `mode`, and returns once the picker shows that row checked                                                      | `ElementNotFound` when the picker has no row for `mode`                                                                                             |

## Milestone Dependency Graph

```
M-Gemini-0 (Login Verification)
    │
    ├──► M-Gemini-1 (Chat History)
    │        │
    │        └──► M-Gemini-2 (Load Messages)
    │
    ├──► M-Gemini-3 (New Chat)
    │        │
    │        └──► M-Gemini-4 (Prompt Submission)
    │                 │
    │                 └──► M-Gemini-5 (Streaming)
    │                          │
    │                          └──► M-Gemini-7 (Deep Research)
    │
    ├──► M-Gemini-6 (Quality Mode)
    │
    ├──► M-Gemini-8 (Gems)
    │
    └──► M-Gemini-9 (Workspace Integration)
```

## References

- [ChatInterface-Design.md](./ChatInterface-Design.md) - Shared trait design
- [Gemini milestones](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) (LEGACY-M10)
- [Gemini Deep Research](https://ai.google.dev/gemini-api/docs/deep-research) - Deep Research API docs

# Grok Adapter Design Document

## Status: MUST IMPLEMENT

This document specifies the xAI Grok adapter implementation.

## Service Overview

| Property       | Value               |
| -------------- | ------------------- |
| Service ID     | `grok`              |
| Display Name   | Grok                |
| Primary URL    | `https://grok.com`  |
| Authentication | X (Twitter) Account |
| Guest Access   | Limited             |

## Supported Features

| Feature            | Supported | Tier Required | Notes                         |
| ------------------ | --------- | ------------- | ----------------------------- |
| `ExtendedThinking` | Yes       | Per account   | Model menu: Expert, Heavy     |
| `DeepResearch`     | No        | -             | No DeepSearch control         |
| `AgentMode`        | No        | -             | Not a native feature          |
| `WebSearch`        | Yes       | Free          | Integrated (real-time X data) |
| `CodeExecution`    | Yes       | Premium       | Grok Studio                   |
| `ImageGeneration`  | Yes       | Premium       | Grok Imagine                  |
| `VideoGeneration`  | Yes       | Premium       | Grok Imagine                  |
| `FileUpload`       | Yes       | Free          | Images, documents             |
| `VoiceInput`       | Yes       | Free          | Voice mode button             |
| `Artifacts`        | No        | -             | Not supported                 |
| `Canvas`           | No        | -             | Not supported                 |
| `ModelSelection`   | Yes       | Free          | Auto, Fast, Expert, Heavy     |
| `ChatHistory`      | Yes       | Free          | Requires sign-in              |
| `ChatExport`       | No        | -             | Not directly supported        |
| `ChatSharing`      | No        | -             | Not directly supported        |

## Unique Features

### Reasoning models

Grok has no reasoning toggle and no DeepSearch control: the composer, the model
menu and the attach menu offer neither. Reasoning depth is the model chosen in
the model menu (Auto, Fast, Expert, Heavy, Build). `set_extended_thinking` maps
`Instant` to Fast, `Think` and `XThink` to Expert, and `DeepThink` to Heavy, or
Expert when the account does not offer Heavy, reporting the substitution. Which models an account offers is recorded per profile
(`specs/Agent-Browsers/Agent-Browser-Profiles.md`, "Account capabilities"), not
in this table. The observed controls are in
`electron-app/src/main/browser-automation/adapters/docs/Grok.design.md`,
"Live UI state".

### Grok Imagine

Image and video generation:

- Text-to-image generation
- Text-to-video with audio
- Separate `/imagine` interface

### Real-Time X Data

Unique integration with X (Twitter):

- Access to recent posts
- Trending topics
- User mentions and context

## Selectors

### Core Selectors

```rust
impl GrokAdapter {
    fn input_selector(&self) -> Selector {
        Selector::new("div[role=\"textbox\"][aria-label=\"Ask Grok anything\"]")
            .with_fallback("[contenteditable=\"true\"]")
            .with_description("Main prompt input")
    }

    fn submit_selector(&self) -> Selector {
        Selector::new("button[aria-label=\"Submit\"]")
            .with_description("Submit message button")
    }

    fn stop_selector(&self) -> Option<Selector> {
        Some(Selector::new("button[aria-label=\"Stop\"]"))
    }

    fn response_container_selector(&self) -> Selector {
        Selector::new("[data-message-role=\"assistant\"]")
            .with_fallback(".grok-response")
            .with_description("Grok response container")
    }
}
```

### Authentication Selectors

```rust
const LOGGED_IN_SELECTORS: &[&str] = &[
    "img[src*=\"pbs.twimg.com\"]", // X profile image
    "[data-testid=\"user-avatar\"]",
];

const LOGGED_OUT_SELECTORS: &[&str] = &[
    "a[href=\"/sign-in\"]",
    "a[href=\"/sign-up\"]",
];

const SIGN_IN_URL: &str = "https://grok.com/sign-in";
```

### Feature Selectors

```rust
// Model selection: the button reads "Model: <name>"
const MODEL_SELECT: &str = "button[aria-label^=\"Model:\"]";
const MODEL_OPTION: &str = "[role=\"menuitemcheckbox\"]"; // Auto, Fast, Expert, Heavy, Build

// Reasoning trace of a reasoning model's answer
const THINKING_INDICATOR: &str = "[data-testid=\"thinking-indicator\"]";
const THINKING_CONTENT: &str = "[data-testid=\"thinking-content\"]";

// Imagine
const IMAGINE_BUTTON: &str = "a[href=\"/imagine\"]";

// Voice
const VOICE_MODE_BUTTON: &str = "button[aria-label=\"Enter voice mode\"]";

// Settings
const SETTINGS_BUTTON: &str = "button[aria-label=\"Settings\"]";

// Upload
const ATTACH_BUTTON: &str = "button[aria-label=\"Attach\"]";
```

## URL Patterns

| Pattern                      | Description            |
| ---------------------------- | ---------------------- |
| `https://grok.com/`          | Home / New chat        |
| `https://grok.com/chat/{id}` | Existing conversation  |
| `https://grok.com/sign-in`   | Sign in page           |
| `https://grok.com/sign-up`   | Sign up page           |
| `https://grok.com/imagine`   | Image/video generation |
| `https://grok.com/settings`  | Settings               |

## Implementation Milestones

### M-Grok-0: Login Verification

**Dependencies**: M0.L

```rust
#[tokio::test]
async fn test_grok_login_verification() {
    let adapter = GrokAdapter::new();
    let page = launch_with_profile("grok-main").await?;

    // `grok-main` is a profile signed in to the service; without it the test
    // cannot run and fails, it does not pass.
    let status = adapter.verify_login(&page).await?;
    assert!(
        matches!(status, LoginStatus::Authenticated { .. }),
        "a signed-in profile must verify as authenticated, got {status:?}"
    );
}
```

---

### M-Grok-1: Chat History Listing

**Dependencies**: M-Grok-0

```rust
#[tokio::test]
async fn test_grok_list_chats() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

    let chats = adapter.list_chats(&page, &Default::default()).await?;
    for chat in &chats {
        println!("Chat: {} - {:?}", chat.id, chat.title);
    }
}
```

---

### M-Grok-2: Load Chat Messages

**Dependencies**: M-Grok-1

```rust
#[tokio::test]
async fn test_grok_load_chat_messages() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

    let chats = adapter.list_chats(&page, &ListChatsOptions { limit: Some(1), ..Default::default() }).await?;
    if let Some(chat) = chats.first() {
        let session = adapter.load_chat(&page, &chat.id).await?;
        assert!(!session.messages().is_empty());
    }
}
```

---

### M-Grok-3: New Chat Creation

**Dependencies**: M-Grok-0

```rust
#[tokio::test]
async fn test_grok_new_chat() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

    let session = adapter.new_chat(&page).await?;
    assert!(session.messages().is_empty());
}
```

---

### M-Grok-4: Prompt Submission

**Dependencies**: M-Grok-3

```rust
#[tokio::test]
async fn test_grok_submit_prompt() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

    adapter.new_chat(&page).await?;
    let response = adapter.submit_and_wait(&page, "What is 2+2?", &Default::default()).await?;
    assert!(response.content.contains("4"));
}
```

---

### M-Grok-5: Streaming Observation

**Dependencies**: M-Grok-4

```rust
#[tokio::test]
async fn test_grok_streaming() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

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

### M-Grok-6: Model Selection

**Dependencies**: M-Grok-0

```rust
#[tokio::test]
async fn test_grok_model_selection() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

    let models = adapter.available_models();
    println!("Available models: {:?}", models);

    if models.len() > 1 {
        adapter.select_model(&page, &models[0].id).await?;
    }
}
```

---

### M-Grok-7: Reasoning Model

**Dependencies**: M-Grok-5, M-Grok-6

```rust
#[tokio::test]
async fn test_grok_reasoning_model() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

    adapter.set_extended_thinking(&page, ThinkingLevel::DeepThink).await?;

    // The model menu shows the mapped model: Heavy, or Expert when the account
    // does not offer Heavy
    let label = page.locator(MODEL_SELECT).text_content().await?;
    assert!(
        label.contains("Heavy") || label.contains("Expert"),
        "model menu reads {label:?}, not a reasoning model"
    );

    adapter.new_chat(&page).await?;
    let stream = adapter.submit_prompt(
        &page,
        "Solve this step by step: What is 15% of 240?",
        &Default::default(),
    ).await?;
    let events: Vec<_> = stream.collect().await;

    assert!(events.iter().any(|e| matches!(e, ChatStreamEvent::Completed { .. })));
    // collect_text: the last TextReplace followed by the TextDeltas after it
    let answer = collect_text(&events);
    assert!(answer.contains("36"), "answer {answer:?} lacks 36");
}
```

**Acceptance Criteria**:

- [ ] `DeepThink` leaves the model menu on Heavy, or on Expert with the substitution reported
- [ ] The answer completes and contains the result

---

### M-Grok-8: No Deep Research

**Dependencies**: M-Grok-0

Grok offers no deep research control, so the adapter refuses it rather than
sending an ordinary prompt.

```rust
#[tokio::test]
async fn test_grok_refuses_deep_research() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

    assert!(!adapter.supports(ChatFeature::DeepResearch));
    let result = adapter.start_deep_research(&page, "Latest AI news", &Default::default()).await;
    assert!(matches!(
        result,
        Err(ChatError::FeatureNotSupported(ChatFeature::DeepResearch))
    ));
}
```

---

### M-Grok-9: Grok Imagine (Premium)

**Dependencies**: M-Grok-0, Premium subscription

```rust
#[tokio::test]
#[ignore = "Requires Premium subscription"]
async fn test_grok_imagine() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

    if !adapter.supports(ChatFeature::ImageGeneration) {
        return;
    }

    let grok = adapter.as_grok_service();

    grok.open_imagine(&page).await?;

    let images = grok.generate_image(
        &page,
        "A futuristic city with flying cars",
        &GrokImageOptions::default(),
    ).await?;

    assert!(!images.is_empty());
}
```

---

### M-Grok-10: Real-Time X Data

**Dependencies**: M-Grok-4

```rust
#[tokio::test]
async fn test_grok_realtime_data() {
    let adapter = GrokAdapter::new();
    let page = launch_authenticated("grok-main").await?;

    let grok = adapter.as_grok_service();

    // Enable real-time X data (usually on by default)
    grok.set_realtime_data(&page, true).await?;

    adapter.new_chat(&page).await?;
    let response = adapter.submit_and_wait(
        &page,
        "What's trending on X right now?",
        &Default::default(),
    ).await?;

    // Response should contain recent X/Twitter references
    assert!(!response.content.is_empty());
}
```

## Grok-Specific Interface

```rust
#[async_trait]
impl GrokService for GrokAdapter {
    async fn get_thinking_content(&self, page: &Page) -> Result<Option<String>, ChatError> {
        // Extract thinking content from response
        todo!()
    }

    async fn open_imagine(&self, page: &Page) -> Result<(), ChatError> {
        page.goto("https://grok.com/imagine").await?;
        Ok(())
    }

    async fn generate_image(
        &self,
        page: &Page,
        prompt: &str,
        options: &GrokImageOptions,
    ) -> Result<Vec<GeneratedImage>, ChatError> {
        todo!()
    }

    async fn set_realtime_data(&self, page: &Page, enabled: bool) -> Result<(), ChatError> {
        // Toggle real-time X data integration
        todo!()
    }
}

#[derive(Debug, Clone, Default)]
pub struct GrokImageOptions {
    pub count: Option<usize>,
    pub style: Option<String>,
    pub aspect_ratio: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GeneratedImage {
    pub url: String,
    pub prompt: String,
    pub revised_prompt: Option<String>,
}
```

## Milestone Dependency Graph

```
M-Grok-0 (Login Verification)
    │
    ├──► M-Grok-1 (Chat History)
    │        │
    │        └──► M-Grok-2 (Load Messages)
    │
    ├──► M-Grok-3 (New Chat)
    │        │
    │        └──► M-Grok-4 (Prompt Submission)
    │                 │
    │                 ├──► M-Grok-5 (Streaming)
    │                 │        │
    │                 │        ├──► M-Grok-7 (Reasoning Model)
    │                 │        │
    │                 │        └──► M-Grok-8 (No Deep Research)
    │                 │
    │                 └──► M-Grok-10 (Real-Time X Data)
    │
    ├──► M-Grok-6 (Model Selection)
    │
    └──► M-Grok-9 (Grok Imagine)
```

## References

- [ChatInterface-Design.md](./ChatInterface-Design.md) - Shared trait design
- [Grok milestones](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) (LEGACY-M10)
- [xAI Grok](https://x.ai/grok) - Official Grok page
- [Grok Model Card](https://data.x.ai/) - Model documentation

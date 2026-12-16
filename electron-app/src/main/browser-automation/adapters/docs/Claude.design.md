# Claude.ai Adapter Design Document

## Historical scope

> Design snapshot at `61cf092f1f`. The [migration inventory](../../../../../../docs/archive/milestone-status/adapters.md#claude) links to the active plan.
> Treat the code, UI observations and acceptance checklists below as historical evidence.

## Service Overview

| Property       | Value                 |
| -------------- | --------------------- |
| Service ID     | `claude`              |
| Display Name   | Claude                |
| Primary URL    | `https://claude.ai`   |
| Authentication | Email, Google SSO     |
| Guest Access   | No (requires account) |

## Live UI state (observed 2026-12-02)

Probed with the managed profiles through `ah browser run-script`. Of the six profiles
checked, only `claude-minted` is signed in to claude.ai (a Max 20x organization,
`rate_limit_tier` `default_claude_max_20x`); the other five (among them
`lim-claude-default`, `lim-default` and `profile-2`) land on `/login`. It is also the
profile `ah ask` chooses for Claude when several qualify (first by name). `claude-minted` answers every prompt with
"Usage limit reached", so no real reply could be observed live; the reply reader is
tested against fixtures of the observed structure.

| Element        | 2026-12-02 DOM                                                                                                                                                                                               |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Composer       | `div[contenteditable][role=textbox][data-testid="chat-input"]` (ProseMirror/tiptap), aria-label "Write your prompt to Claude" / "Incognito chat. …"                                                          |
| Send           | `button[data-testid="chat-input-send"][aria-label="Send message"]`                                                                                                                                           |
| Transcript     | `[data-testid="transcript-list"][role=feed]` › `article[data-transcript-row][data-perf-row="human"\|"assistant"]`                                                                                            |
| User turn      | `[data-testid="user-message"]`, plus a `[data-testid="user-message-actions"]` toolbar whose `<time>` reads "just now"                                                                                        |
| Assistant turn | `[data-testid="assistant-message"][data-is-streaming="true\|false"]`                                                                                                                                         |
| Limit banner   | `[data-testid="message-warning"][role=status]` "Usage limit reached" inside an empty (`[data-empty]`) assistant turn                                                                                         |
| Model / effort | `[data-testid="model-selector-dropdown"]` ("Model: Opus 5.5 Medium"): `menuitemradio` Fable 5.2 · Opus 5.5 · Sonnet 5.5 · Haiku 5.5, and an "Effort" submenu Low · Medium (recommended) · High · Extra · Max |
| Research       | composer "+" `[data-testid="chat-input-attach"]` › `[role=menuitemcheckbox][data-testid="add-menu-research"]` "Research"                                                                                     |
| Incognito      | `https://claude.ai/new?incognito` ("You're incognito …")                                                                                                                                                     |

**Why `ah ask --instant` returned "Reply with the single word PONG.just now".** The old
reader fell back to a page-wide `[class*="message"]` sweep when the assistant turn had no
text yet, landed on the user's turn, and read it with `textContent` (prompt + timestamp).
The reader is now `claude/transcript-dom.ts`: only the latest assistant turn, only once it
is newer than the turns present before the submit, with its chrome skipped.

**Mapping (2026-12-02).** `instant` → Effort Low, `think` → High, `xthink` → Extra,
`deep-think` → Max (the model is left as chosen). A level the account does not offer falls
back to the next lower one and is reported. `--deep-research` turns on Research. A usage
limit is a typed `CapabilityUnavailable` naming the profile, recorded in the profile's
`capabilities.json` with a cooldown. `--incognito` now opens `/new?incognito`; before, Claude
had no temporary-chat URL and `--incognito` silently used a normal chat.

**Live checks (2026-12-02, development build, `ah ask --incognito` from the checkout).**
`--instant` now fails with the typed outcome `Claude answered "Usage limit reached" (the
account's usage limit is reached) (profile claude-minted)` instead of returning the user's
own message. **Open:** `--deep-think` (Effort Max) on the same usage-limited account did not
produce an answer or a limit message: in one run the assistant turn opened and was removed
(nothing in the transcript said why); in another the page returned to `/new` and the prompt
was never sent. It now fails within about a minute ("did not accept the prompt …, page
state: …") instead of waiting out the timeout. A real Claude reply at any effort could not be
observed, because no checked profile has usage left; `--deep-research` was not run live.

## Supported Features

| Feature            | Supported | Tier Required | Notes                           |
| ------------------ | --------- | ------------- | ------------------------------- |
| `ExtendedThinking` | Yes       | Pro/Max       | Visible reasoning chain         |
| `DeepResearch`     | No        | -             | Not a native feature            |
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
| `ChatExport`       | Yes       | Free          | Settings -> Privacy             |
| `ChatSharing`      | Yes       | Free          | Share conversation link         |
| `McpIntegration`   | Yes       | Pro/Max       | Connect external services       |

## Unique Features

### Extended Thinking

Claude's extended thinking is a distinct feature that:

- Shows reasoning chain in expandable "Thinking" section
- Can be configured with a token budget (1,024 - 128,000 tokens)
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

```typescript
import { selector, Selector } from '../selector';

export const claudeSelectors = {
  input: selector('[data-testid="prompt-textarea"]')
    .withFallback('div[contenteditable="true"]')
    .withFallback('.ProseMirror')
    .withDescription('Main prompt input (contenteditable)'),

  submit: selector('[data-testid="send-button"]')
    .withFallback('button[aria-label="Send"]')
    .withFallback('button:has-text("Send")')
    .withDescription('Send message button'),

  stop: selector('[data-testid="stop-button"]')
    .withFallback('button[aria-label="Stop"]')
    .withDescription('Stop generation button'),

  responseContainer: selector('[data-message-role="assistant"]')
    .withFallback('[data-testid="assistant-message"]')
    .withDescription('Assistant message container'),

  userMessage: selector('[data-message-role="user"]')
    .withFallback('[data-testid="user-message"]')
    .withDescription('User message'),

  assistantMessage: selector('[data-message-role="assistant"]')
    .withFallback('[data-testid="assistant-message"]')
    .withDescription('Assistant message'),

  systemMessage: selector('[data-message-role="system"]').withDescription('System message'),

  streamingIndicator: selector('[data-testid="stop-button"]')
    .withFallback('[data-streaming="true"]')
    .withDescription('Streaming indicator'),
};
```

### Authentication Selectors

```typescript
export const claudeAuthSelectors = {
  // Logged-in detection
  loggedIn: ['[data-testid="user-menu"]', '.user-avatar', '[data-testid="account-menu"]'],

  // Logged-out detection (login page)
  loggedOut: [
    '[data-testid="login-with-google"]',
    '[data-testid="email"]',
    '[data-testid="continue"]',
  ],

  // Profile/Settings access
  settingsUrl: 'https://claude.ai/settings',
  usageUrl: 'https://claude.ai/settings/usage',
};
```

### History Selectors

```typescript
export const claudeHistorySelectors = {
  sidebar: selector('[data-testid="conversation-list"]')
    .withFallback('.conversation-sidebar')
    .withFallback('nav.conversation-list')
    .withDescription('Conversation history sidebar'),

  chatItem: selector('[data-testid="conversation-item"]')
    .withFallback('a[href^="/chat/"]')
    .withDescription('Individual conversation item'),

  newChat: selector('[data-testid="new-chat-button"]')
    .withFallback('a[href="/new"]')
    .withFallback('button:has-text("New chat")')
    .withDescription('New chat button'),
};
```

### Extended Thinking Selectors

```typescript
export const claudeThinkingSelectors = {
  // Thinking toggle/dropdown
  thinkingToggle: '[data-testid="thinking-toggle"]',
  thinkingDropdown: '[data-testid="thinking-dropdown"]',
  thinkingContent: '[data-testid="thinking-content"]',

  // Thinking is often shown as expandable section
  thinkingExpandButton: 'button:has-text("Thinking")',
  thinkingContainer: '.thinking-container',
};
```

### Artifact Selectors

```typescript
export const claudeArtifactSelectors = {
  // Artifact panel
  panel: '[data-testid="artifact-panel"]',
  container: '[data-testid="artifact-container"]',
  content: '[data-testid="artifact-content"]',

  // Artifact controls
  runButton: '[data-testid="artifact-run"]',
  copyButton: '[data-testid="artifact-copy"]',
  downloadButton: '[data-testid="artifact-download"]',
};
```

### Feature Selectors

```typescript
export const claudeFeatureSelectors = {
  // Model selection
  modelSelector: '[data-testid="model-selector"]',
  modelOptionOpus: '[data-testid="model-option-opus"]',
  modelOptionSonnet: '[data-testid="model-option-sonnet"]',
  modelOptionHaiku: '[data-testid="model-option-haiku"]',

  // File upload
  uploadButton: '[data-testid="upload-button"]',
  fileInput: 'input[type="file"]',

  // Projects
  projectSelector: '[data-testid="project-selector"]',
  projectList: '[data-testid="project-list"]',
};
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

## Implementation

### ClaudeAdapter Class

```typescript
import { Frame } from 'playwright';
import {
  ChatServiceAdapter,
  LoginStatus,
  ChatFeature,
  ChatSession,
  MessageRole,
} from '../base-adapter';
import {
  ChatStreamEvent,
  SubmitOptions,
  ChatResponse,
  ListChatsOptions,
  ChatSummary,
  ArtifactInfo,
} from '../types';
import {
  claudeSelectors,
  claudeAuthSelectors,
  claudeHistorySelectors,
  claudeThinkingSelectors,
  claudeArtifactSelectors,
  claudeFeatureSelectors,
} from './selectors';
import { ChatError } from '../errors';

export class ClaudeAdapter extends ChatServiceAdapter {
  readonly serviceId = 'claude';
  readonly displayName = 'Claude';
  readonly primaryUrl = 'https://claude.ai';

  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.WebSearch,
    ChatFeature.FileUpload,
    ChatFeature.Artifacts,
    ChatFeature.ChatHistory,
    ChatFeature.ChatExport,
    ChatFeature.ChatSharing,
    // Pro/Max features - detected dynamically
    // ChatFeature.ExtendedThinking,
    // ChatFeature.ModelSelection,
    // ChatFeature.McpIntegration,
  ]);

  supports(feature: ChatFeature): boolean {
    return ClaudeAdapter.SUPPORTED_FEATURES.has(feature);
  }

  supportedFeatures(): Set<ChatFeature> {
    return new Set(ClaudeAdapter.SUPPORTED_FEATURES);
  }

  availableModels() {
    return [
      {
        id: 'opus',
        displayName: 'Claude Opus',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: true,
      },
      {
        id: 'sonnet',
        displayName: 'Claude Sonnet',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: false,
      },
      {
        id: 'haiku',
        displayName: 'Claude Haiku',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
    ];
  }

  // === Selectors ===
  inputSelector() {
    return claudeSelectors.input;
  }
  submitSelector() {
    return claudeSelectors.submit;
  }
  stopSelector() {
    return claudeSelectors.stop;
  }
  responseContainerSelector() {
    return claudeSelectors.responseContainer;
  }
  messageSelector(role: MessageRole) {
    switch (role) {
      case MessageRole.User:
        return claudeSelectors.userMessage;
      case MessageRole.Assistant:
        return claudeSelectors.assistantMessage;
      case MessageRole.System:
        return claudeSelectors.systemMessage;
    }
  }
  streamingIndicatorSelector() {
    return claudeSelectors.streamingIndicator;
  }
  sidebarSelector() {
    return claudeHistorySelectors.sidebar;
  }
  chatItemSelector() {
    return claudeHistorySelectors.chatItem;
  }
  newChatSelector() {
    return claudeHistorySelectors.newChat;
  }

  // === Implementation - see milestones below ===
}
```

## Implementation Milestones

### M-Claude-0: Login Verification

**Goal**: Verify that the browser profile is authenticated to Claude.ai.

**Dependencies**: M0.L (Manual Login Setup)

**Implementation**:

1. Navigate to `https://claude.ai/settings`
2. Wait for page load (max 10s)
3. If redirected to `/login`, return `NotAuthenticated`
4. Check for logged-in indicators (user menu)

**Test**: `claude-adapter.spec.ts::test_claude_login_verification`

```typescript
import { test, expect } from '@playwright/test';
import { ClaudeAdapter } from '../src/main/browser-automation/adapters/claude';
import { playwrightManager } from '../src/main/browser-automation/playwright-manager';

test('Claude login verification', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(
    'https://claude.ai/settings',
    false,
  );

  const status = await adapter.verifyLogin(webview);

  if (status.status === 'authenticated') {
    console.log(`Logged in: ${status.username}`);
  } else if (status.status === 'not_authenticated') {
    console.log('Not authenticated - manual login required');
  } else {
    throw new Error(`Unexpected status: ${JSON.stringify(status)}`);
  }

  await playwrightManager.shutdown();
});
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

**Test**: `claude-adapter.spec.ts::test_claude_list_chats`

```typescript
test('Claude list chats', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const chats = await adapter.listChats(webview, {});

  for (const chat of chats) {
    expect(chat.id).toBeTruthy();
    expect(chat.url).toMatch(/\/chat\//);
    console.log(`Chat: ${chat.id} - ${chat.title}`);
  }

  await playwrightManager.shutdown();
});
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

**Test**: `claude-adapter.spec.ts::test_claude_load_chat_messages`

```typescript
test('Claude load chat messages', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const chats = await adapter.listChats(webview, { limit: 1 });
  const chat = chats[0];
  expect(chat).toBeDefined();

  const session = await adapter.loadChat(webview, chat.id);
  const messages = session.messages();

  expect(messages.length).toBeGreaterThanOrEqual(2);
  expect(messages.some(m => m.role === MessageRole.User)).toBe(true);
  expect(messages.some(m => m.role === MessageRole.Assistant)).toBe(true);

  await playwrightManager.shutdown();
});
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

**Test**: `claude-adapter.spec.ts::test_claude_new_chat`

```typescript
test('Claude new chat', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const session = await adapter.newChat(webview);

  expect(session.messages()).toHaveLength(0);

  await playwrightManager.shutdown();
});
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

**Test**: `claude-adapter.spec.ts::test_claude_submit_prompt`

```typescript
test('Claude submit prompt', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  await adapter.newChat(webview);

  const response = await adapter.submitAndWait(
    webview,
    'What is 2 + 2? Reply with just the number.',
    {},
  );

  expect(response.content).toBeTruthy();
  expect(response.content).toContain('4');

  await playwrightManager.shutdown();
});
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

**Test**: `claude-adapter.spec.ts::test_claude_streaming`

```typescript
test('Claude streaming', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  await adapter.newChat(webview);

  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.submitPrompt(webview, 'Count from 1 to 5.', {})) {
    events.push(event);
  }

  expect(events.some(e => e.event === 'started')).toBe(true);
  expect(events.some(e => e.event === 'completed')).toBe(true);
  expect(events.filter(e => e.event === 'text_delta').length).toBeGreaterThan(1);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Yields started event
- [ ] Yields text_delta events
- [ ] Yields completed event

---

### M-Claude-6: Model Selection

**Goal**: Change the active model.

**Dependencies**: M-Claude-0

**Test**: `claude-adapter.spec.ts::test_claude_model_selection`

```typescript
test('Claude model selection', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  // Check available models (depends on subscription)
  const models = adapter.availableModels();

  if (models.length > 1) {
    const target = models[0];
    await adapter.selectModel(webview, target.id);
    const current = await adapter.currentModel(webview);
    expect(current).toBe(target.id);
  }

  await playwrightManager.shutdown();
});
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

1. Enable extended thinking toggle
2. Set thinking budget (optional)
3. Submit prompt
4. Observe thinking_delta events

**Test**: `claude-adapter.spec.ts::test_claude_extended_thinking`

```typescript
test.skip('Claude extended thinking (requires Pro/Max)', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  if (!adapter.supports(ChatFeature.ExtendedThinking)) {
    return;
  }

  const claude = adapter as ClaudeService;

  // Enable extended thinking
  await adapter.setExtendedThinking(webview, true, 10000);

  await adapter.newChat(webview);

  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.submitPrompt(
    webview,
    'What is the square root of 144? Think through this step by step.',
    {},
  )) {
    events.push(event);
  }

  // Should have thinking events
  const hasThinking = events.some(e => e.event === 'thinking_delta');
  expect(hasThinking).toBe(true);

  // Get thinking content
  const thinking = await claude.getThinkingContent(webview);
  expect(thinking).toBeTruthy();

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Detects extended thinking availability
- [ ] Enables/disables thinking
- [ ] Sets thinking budget
- [ ] Yields thinking_delta events
- [ ] Extracts thinking content

---

### M-Claude-8: Artifact Detection

**Goal**: Detect and list artifacts in responses.

**Dependencies**: M-Claude-4

**Implementation**:

1. Submit prompt that generates artifact
2. Detect artifact in response
3. List artifact details

**Test**: `claude-adapter.spec.ts::test_claude_artifact_detection`

```typescript
test('Claude artifact detection', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const claude = adapter as ClaudeService;

  await adapter.newChat(webview);

  // Submit prompt that should generate code artifact
  const response = await adapter.submitAndWait(
    webview,
    'Write a Python function that calculates factorial. Put it in an artifact.',
    {},
  );

  // Check for artifacts
  const artifacts = await claude.listArtifacts(webview);

  // The prompt asks for an artifact by name; a reply without one is a failure
  expect(artifacts.length).toBeGreaterThan(0);
  const artifact = artifacts[0];
  expect(artifact.artifactType.type).toBe('code');

  await claude.openArtifact(webview, artifact.id);
  await expect(webview.locator(claudeArtifactSelectors.panel)).toBeVisible();

  await expect(claude.openArtifact(webview, 'no-such-artifact')).rejects.toMatchObject({
    code: 'ElementNotFound',
  });

  // A Python artifact has no preview to run
  await expect(claude.runArtifact(webview, artifact.id)).rejects.toMatchObject({
    code: 'InvalidParameter',
  });

  await playwrightManager.shutdown();
});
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

**Test**: `claude-adapter.spec.ts::test_claude_artifact_streaming`

```typescript
test('Claude artifact streaming', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  await adapter.newChat(webview);

  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.submitPrompt(
    webview,
    "Create an HTML page with a button that says 'Click me'. Put it in an artifact.",
    {},
  )) {
    events.push(event);
  }

  // The prompt asks for an artifact, so the stream must carry one
  expect(events.some(e => e.event === 'artifact_start')).toBe(true);
  expect(events.some(e => e.event === 'artifact_delta')).toBe(true);
  expect(events.some(e => e.event === 'artifact_end')).toBe(true);

  // The HTML artifact has a preview: running it shows the button
  const claude = adapter as ClaudeService;
  const artifacts = await claude.listArtifacts(webview);
  const html = artifacts.find(a => a.artifactType.type === 'html');
  expect(html, 'the HTML artifact is listed').toBeDefined();
  await claude.runArtifact(webview, html!.id);
  await expect(webview.locator(claudeArtifactSelectors.content)).toContainText('Click me');

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Yields artifact_start event
- [ ] Yields artifact_delta events
- [ ] Yields artifact_end event
- [ ] Runs the HTML artifact's preview

---

### M-Claude-10: Projects (Pro/Max)

**Goal**: List and select projects.

**Dependencies**: M-Claude-0, Pro/Max subscription

**Test**: `claude-adapter.spec.ts::test_claude_projects`

```typescript
test.skip('Claude projects (requires Pro/Max)', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const claude = adapter as ClaudeService;

  // The test account holds a project named `ah-test-project`
  const projects = await claude.listProjects(webview);
  const project = projects.find(p => p.name === 'ah-test-project');
  expect(project, "the test account's project is listed").toBeDefined();

  await claude.selectProject(webview, project!.id);
  expect(webview.url()).toContain(`/project/${project!.id}`);

  await expect(claude.selectProject(webview, 'no-such-project')).rejects.toMatchObject({
    code: 'ElementNotFound',
  });

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Lists available projects
- [ ] Selects project
- [ ] Verifies project context applied

---

### M-Claude-11: Chat Export

**Goal**: Trigger conversation export.

**Dependencies**: M-Claude-0

**Test**: `claude-adapter.spec.ts::test_claude_export`

```typescript
test('Claude export', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  // Navigate to privacy settings
  await webview.goto('https://claude.ai/settings/privacy');

  // Find export button
  const exportButton = await webview.$('button:has-text("Export")');
  expect(exportButton).not.toBeNull();

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Navigates to export settings
- [ ] Locates export functionality

---

### M-Claude-12: MCP Status (Pro/Max)

**Goal**: Read the account's connectors and their connection state.

**Dependencies**: M-Claude-0, Pro/Max subscription

**Test**: `claude-adapter.spec.ts::test_claude_mcp_status`

```typescript
test.skip('Claude MCP status (requires Pro/Max)', async () => {
  const adapter = new ClaudeAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const claude = adapter as ClaudeService;

  // The test account has a custom connector named `ah-test-connector`
  const servers = await claude.mcpStatus(webview);
  expect(servers.map(s => s.name)).toContain('ah-test-connector');

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Lists each connector of the account with its connection state
- [ ] Rejects with `FeatureNotSupported` for an account without connectors

## Claude-Specific Service Interface

Each operation does what
[Claude-Adapter.md § Claude-Specific Interface](../../../../../../crates/cloud-providers/docs/Claude-Adapter.md#claude-specific-interface)
specifies for its Rust counterpart, and fails with the `ChatError` code of the
same name: no operation resolves without having acted, and an empty list means
the page shows none.

```typescript
export interface ClaudeService extends ChatServiceAdapter {
  /** Set extended thinking budget (1024-128000 tokens) */
  setThinkingBudget(frame: Frame, tokens: number): Promise<void>;

  /** Get thinking content from last response */
  getThinkingContent(frame: Frame): Promise<string | null>;

  /** List artifacts in current chat */
  listArtifacts(frame: Frame): Promise<ArtifactInfo[]>;

  /** Open artifact panel for specific artifact */
  openArtifact(frame: Frame, artifactId: string): Promise<void>;

  /** Run artifact (for executable artifacts like React) */
  runArtifact(frame: Frame, artifactId: string): Promise<void>;

  /** List projects */
  listProjects(frame: Frame): Promise<ProjectInfo[]>;

  /** Select project */
  selectProject(frame: Frame, projectId: string): Promise<void>;

  /** Get MCP server status */
  mcpStatus(frame: Frame): Promise<McpServerInfo[]>;
}

function parseArtifactType(typeAttr: string): ArtifactType {
  switch (typeAttr) {
    case 'code':
      return { type: 'code', language: 'unknown' };
    case 'document':
      return { type: 'document' };
    case 'html':
      return { type: 'html' };
    case 'svg':
      return { type: 'svg' };
    case 'mermaid':
      return { type: 'mermaid' };
    case 'react':
      return { type: 'react' };
    case 'markdown':
      return { type: 'markdown' };
    default:
      return { type: 'other', name: typeAttr };
  }
}
```

## Milestone Dependency Graph

```
M-Claude-0 (Login Verification)
    |
    +---> M-Claude-1 (Chat History Listing)
    |        |
    |        +---> M-Claude-2 (Load Chat Messages)
    |
    +---> M-Claude-3 (New Chat Creation)
    |        |
    |        +---> M-Claude-4 (Prompt Submission)
    |                 |
    |                 +---> M-Claude-5 (Streaming)
    |                 |        |
    |                 |        +---> M-Claude-7 (Extended Thinking)
    |                 |        |
    |                 |        +---> M-Claude-9 (Artifact Streaming)
    |                 |
    |                 +---> M-Claude-8 (Artifact Detection)
    |
    +---> M-Claude-6 (Model Selection)
    |
    +---> M-Claude-10 (Projects)
    |
    +---> M-Claude-11 (Chat Export)
    |
    +---> M-Claude-12 (MCP Status)
```

## Maildir Export Advanced Features

The following advanced features extend the Maildir-based chat export system. See [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) for detailed specifications.

### M-Claude-Export-Incr: Incremental Updates

**Applicable**: ✅ Yes

**Requirements**:

- Track `messageCount` and `lastSyncedAt` in Maildir metadata
- Detect new messages in existing conversations
- Detect new conversation threads
- Support `--incremental` flag in chat-sync.ts

**References**: Phase 4 (M-Export-Incr-0 through M-Export-Incr-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Claude-Export-Files: File Attachments

**Applicable**: ✅ Yes (FileUpload feature supported)

**Requirements**:

- Download images, PDFs, documents from conversation messages
- Store in `attachments/{chatid}/` subdirectory
- Include attachment metadata (filename, path, type, size, URL) in JSON
- Handle inline images and document references

**References**: Phase 5 (M-Export-Files-0 through M-Export-Files-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Claude-Export-Artifacts: Artifacts

**Applicable**: ✅ Yes (Artifacts feature supported)

**Requirements**:

- Detect Artifacts in conversation responses
- Extract Artifact content and metadata (type, title, code, etc.)
- Store in `artifacts/{chatid}/` subdirectory with version history
- Link Artifacts to messages in JSON metadata
- Support multiple Artifact types (code, documents, HTML, SVG, Mermaid, React)

**References**: Phase 6 (M-Export-Canvas-0 through M-Export-Canvas-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**Claude-Specific Notes**:

- Artifacts are split-screen previews (not editable like Canvas)
- Available for all users (Free, Pro, Max)
- Support multiple Artifact types:
  - Code (syntax-highlighted)
  - Documents (markdown)
  - HTML/CSS/JS (interactive previews)
  - SVG (vector graphics)
  - Mermaid (diagrams)
  - React (live component preview)
- Track Artifact revisions within same conversation

---

### M-Claude-Export-Thoughts: Extended Thinking & Sources

**Applicable**: ✅ Yes (ExtendedThinking feature for Pro/Max)

**Requirements**:

- Extract extended thinking content from responses
- Extract source citations and references
- Map to email headers (X-Reasoning, X-Sources, X-Tool-Use)
- Include thinking budget information in metadata

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**Claude-Specific Notes**:

- Extended thinking available for Pro/Max users
- Thinking shown in expandable "Thinking" section
- Token budget configurable (1,024 - 128,000 tokens)
- Claude 4 models return summarized thinking by default
- Claude 3.7 Sonnet returns full thinking output
- Streams `thinking_delta` events separately from `text_delta`

---

### M-Claude-Export-Branches: Message Edit Branches

**Applicable**: ✅ Yes (message editing supported)

**Requirements**:

- Track message edit history
- Implement email threading model (Message-ID, In-Reply-To, References)
- Store each message version as separate .eml file
- Create index.json with conversation tree structure
- Support multi-level branching

**References**: Phase 8 (M-Export-Branches-0 through M-Export-Branches-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**Claude-Specific Notes**:

- Claude allows editing user messages
- Edits create conversation branches
- Each branch preserves full context

---

### M-Claude-Export-MCP: MCP Server Integration Tracking

**Applicable**: ✅ Yes (Pro/Max tier - Model Context Protocol)

**Requirements**:

- Detect active MCP servers for conversation
- Track tool calls made through MCP servers
- Capture permission requests and user approvals
- Extract tool call parameters and results
- Store MCP metadata in X-headers

**MCP Server Detection**:

- Check Claude Desktop/Code settings for configured servers
- Identify which servers were available during conversation
- Determine which tools were actually used

**Tool Call Extraction**:

```typescript
interface McpToolCall {
  serverName: string; // e.g., "github", "filesystem", "postgres"
  toolName: string; // e.g., "create_issue", "read_file", "execute_query"
  parameters: Record<string, unknown>;
  timestamp: string;
  result?: {
    success: boolean;
    data?: unknown;
    error?: string;
  };
  permissionGranted: boolean;
}
```

**Export Format**:

Maildir X-headers:

```
X-Claude-MCP-Servers: github,filesystem,postgres
X-Claude-MCP-Tool-Calls: 5
```

Tool calls stored as structured data in message metadata or separate `mcp-tools.json` file.

**UI Indicators**:

- Look for tool use indicators in conversation
- Permission dialogs (if shown in UI)
- Tool results embedded in responses

**Tool Search Feature** (2026):

- Claude Code loads MCP tools on-demand (not all preloaded)
- 46.9% token reduction (51K → 8.5K tokens)
- Only relevant tools loaded based on context
- Export must capture which tools were loaded vs. available

**Test Cases**:

```bash
# Configure test MCP server (filesystem, for example)
# Start conversation that triggers tool use
# Verify export captures:
# - Server name
# - Tool calls with parameters
# - Results returned
# - Permission grants
```

**References**:

- [Model Context Protocol Introduction](https://www.anthropic.com/news/model-context-protocol)
- [Connect Claude Code to MCP](https://code.claude.com/docs/en/mcp)
- [MCP Servers GitHub](https://github.com/modelcontextprotocol/servers)
- [Tool Search Optimization](https://medium.com/@joe.njenga/claude-code-just-cut-mcp-context-bloat-by-46-9-51k-tokens-down-to-8-5k-with-new-tool-search-ddf9e905f734)

**Claude-Specific Notes**:

- MCP integration requires Pro or Max tier
- 1200+ pre-built servers available
- Servers configured in Claude Desktop/Code settings
- Tool calls require user permission (approval dialogs)
- Artifacts can interact with MCP servers
- Tool Search (2026) loads tools dynamically to reduce context

---

### M-Claude-Export-Projects: Project/Workspace Organization

**Applicable**: ✅ Yes (All tiers - Free: 5 projects, Pro/Max: more)

**Requirements**:

- Detect if chat belongs to a project
- Extract project metadata (name, custom instructions, description)
- Track when chat was moved to project (if applicable)
- Capture project archiving status
- Store project association in X-headers

**Project Detection**:

- Check for project indicator in chat UI (dropdown menu)
- Identify project name and ID from UI elements
- Detect if chat is in archived project

**Project Metadata Extraction**:

```typescript
interface ClaudeProjectInfo {
  projectId: string;
  projectName: string;
  projectDescription?: string;
  customInstructions?: string;
  createdAt?: string;
  archivedAt?: string;
  separateMemorySummary?: string; // Each project has separate memory
}
```

**Export Format**:

Maildir X-headers:

```
X-Project-ID: proj_abc123
X-Project-Name: Research Papers Review
X-Project-Custom-Instructions: Always cite sources and use academic tone
X-Project-Archived: false
X-Moved-To-Project-At: 2026-01-20T15:30:00Z
```

Project metadata stored as `project-info.json` file alongside chat export.

**UI Indicators**:

- Dropdown arrow next to chat name (shows "Add to project", "Remove from project", "Move to project")
- Project name displayed in chat header (if assigned)
- Archived badge/indicator for archived projects
- Chat history page shows project groupings

**Moving Chats**:

- **To project**: Dropdown → "Add to project" → select project
- **Between projects**: Dropdown → "Move to project" → select destination
- **From project**: Dropdown → "Remove from project"
- **Bulk operations**: Chat history page allows moving multiple chats at once

**Test Cases**:

```bash
# Create chat in project
# Verify export captures project ID and name

# Move existing chat to project
# Verify export captures move timestamp and project info

# Archive project
# Verify export captures archived status

# Test bulk move operations
# Verify all chats get project metadata
```

**References**:

- [How can I create and manage projects?](https://support.claude.com/en/articles/9519177-how-can-i-create-and-manage-projects)
- [Elephas Claude Projects Guide](https://elephas.app/blog/claude-projects)
- [Claude Projects: Complete Guide](https://medium.com/@melissaonwuka/claude-projects-complete-guide-setup-tutorial-2025-3b9a60033b59)

**Claude-Specific Notes**:

- Free tier: 5 projects
- Pro/Max tier: more projects (exact limit TBD)
- Each project maintains **separate memory summary** (vs. global memory)
- Starred chats (free tier) vs. Projects (paid tier)
- Can bulk move chats from chat history page
- Projects can be archived (still accessible, declutters list)
- Moving chat to project applies project's custom instructions retroactively

---

## References

- [ChatServiceAdapter.design.md](./ChatServiceAdapter.design.md) - Shared interface design
- [Active work](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) - LEGACY-M10
- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) - Advanced export features
- [Claude Documentation](https://docs.claude.com) - Official documentation
- [Extended Thinking](https://docs.claude.com/en/docs/build-with-claude/extended-thinking) - Thinking mode docs

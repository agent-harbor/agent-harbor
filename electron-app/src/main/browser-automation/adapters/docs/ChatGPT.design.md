# ChatGPT Adapter Design Document

## Historical scope

> Design snapshot at `61cf092f1f`. The [migration inventory](../../../../../../docs/archive/milestone-status/adapters.md#chatgpt) links to the active plan.
> Treat the code, UI observations and acceptance checklists below as historical evidence.

## Service Overview

| Property       | Value                               |
| -------------- | ----------------------------------- |
| Service ID     | `chatgpt`                           |
| Display Name   | ChatGPT                             |
| Primary URL    | `https://chatgpt.com`               |
| Authentication | Email, Google, Microsoft, Apple SSO |
| Guest Access   | Yes (limited)                       |

## Live UI state (observed 2026-12-02)

Probed with the managed profiles through `ah browser run-script`. The account behind each
profile, from `/api/auth/session` (`user.email`, `account.planType`):

| Profile                                        | Account            | Plan   |
| ---------------------------------------------- | ------------------ | ------ |
| `chatgpt-01-…`                                 | personal account A | pro    |
| `chatgpt-02-06-…` (named after a work account) | personal account A | pro    |
| `chatgpt-02-19-…` (named after work account E) | personal account A | pro    |
| `chatgpt-03-21-…`                              | personal account A | pro    |
| `chatgpt-04-09-…`                              | work account C     | free   |
| `chatgpt-04-20-…`                              | personal account B | pro    |
| `chatgpt-07-08-…`                              | work account D     | free   |
| two further profiles                           | work account E     | promax |

Profile names do not reliably name the account: profiles named after other addresses are
signed in to personal account A. None of the nine profiles checked is signed in to the work account that the "account lacks
Pro" report named, so that report could not be reproduced (the other profiles that list
ChatGPT were not checked). On personal account A (plan `pro`) the power slider reached
"Pro, 5 of 5."

| Element           | 2026-12-02 DOM                                                                                                                                                                                                                |
| ----------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Reasoning control | `button[aria-label="Select ChatGPT model"]` (text = current level, e.g. "Extra High") opens a menu with `[role=menuitem][data-reasoning-slider]` (aria-label "Power")                                                         |
| Slider            | `[data-model-picker-power-slider]` › `[role=slider]` `aria-valuemin=0 aria-valuemax=4 aria-valuenow=…`; label in the row's `aria-describedby` live status ("Extra High, 4 of 5.", "Pro, 5 of 5.") and in `[data-effort-only]` |
| Composer "+"      | `button[aria-label="Add files and more"]` (no test id, no `aria-haspopup`); its list is `[data-mention-section-items]` / `[data-mention-list-scroll-area]` of plain `<button>`s                                               |
| Deep research     | "Deep research — Get a detailed report" in that list in a **normal** chat; **absent in a temporary chat** (`/?temporary-chat=true`)                                                                                           |
| Menus             | native `popover="auto"` menus (`commandfor`/`command="toggle-popover"`) beside Radix ones                                                                                                                                     |

**Why `--deep-think` failed.** The slider was found and clicked, but its label was read
from `[class*="ViewToggleEffortLabel"]`, which no longer exists, so no label matched
"Pro Extended | Pro". The label is now read by `chatgpt/intelligence.ts`.

**Why `--deep-research` failed.** The "+" button lost `data-testid="composer-plus-btn"`
and `aria-haspopup`, and its list is no longer `.popover .__menu-item`. Under
`--incognito` (the default inside an agent shell) there is also no Deep research to find:
ChatGPT does not offer it in temporary chats. That case is now a typed
`CapabilityUnavailable` ("run without --incognito"), not a selector failure.

**Pro availability.** OpenAI's help center ("GPT-6 and other models in ChatGPT", read
2026-12-02) lists the Pro models for the Pro, Business and Enterprise plans, not for
Free, Go or Plus. When the allowance is used up the model "may be temporarily
unavailable until the allowance resets". So a missing Pro step is read as `not_offered`
on a free/go/plus plan and as `quota_exhausted` otherwise. Either way the adapter now
answers at the highest step offered, says so in the result header
(`Extra High (Pro unavailable: quota_exhausted)`), and records the cooldown in the
profile's `capabilities.json`.

**Live checks (2026-12-02, development build of the automation host, `ah ask --incognito`
from the checkout).** `--instant`: "PONG" in 14.4 s. `--deep-think`: "PONG" in 52.5 s with no
fallback notice, i.e. on the Pro step (the same request failed before the fix). Deep research
was not run live: under `--incognito` it is now the typed "not offered in a temporary chat"
outcome by design, and a non-temporary run was not attempted.

**Deep research (observed 2026-12-03).** Deep research is now an _app_: "Add files and more"
› "Deep research — Get a detailed report" inserts an inline mention into the composer,
`span[app-mention-name="deep-research"]` (`data-prompt-link-label="$deep-research"`), and the
prompt is typed after it. Playwright's `fill` replaced the whole composer and deleted the
mention, so the prompt went out as a plain chat message; the adapter now appends behind the
mention. After the send, the transcript shows only an acknowledgement ("Deep Research has
started working on your request …"); the run and the report live in a cross-origin iframe
titled "Deep research" (`*.web-sandbox.oaiusercontent.com`, with a nested `about:blank` frame),
which reads "Research completed in <1m · 9 citations · 72 searches" above the report card
when done (the probe's run finished within a minute). The adapter returns the report only
once a frame shows that completion line, never the acknowledgement or progress, and fails
after 180 s if no Deep research app frame appears. Temporary chats do not offer Deep research
(see `specs/CLI/ai-workflow.md`, "Deep research and `--incognito`").

**Live check (2026-12-03, development build, `ah ask --service chatgpt --deep-research
--incognito=no`):** a report of 3,546 characters (489 words, "ISO 8601: History, Design, and
Impact", with numbered citations) in 106 s end to end. Before the fixes the same command failed
in 10 s ("Element is not attached to the DOM"), then, with the mention deleted by `fill`, ran as
a plain chat; then waited on a completion line split by digit tickers.

## Supported Features

| Feature            | Supported | Tier Required | Notes                       |
| ------------------ | --------- | ------------- | --------------------------- |
| `ExtendedThinking` | Partial   | Plus/Pro      | Model-dependent (o1, o3)    |
| `DeepResearch`     | Yes       | Plus/Pro      | Via "Research" mode toggle  |
| `AgentMode`        | Yes       | Plus/Pro      | Autonomous task execution   |
| `WebSearch`        | Yes       | Free          | "Search" toggle             |
| `CodeExecution`    | Yes       | Plus/Pro      | Code interpreter            |
| `ImageGeneration`  | Yes       | Plus/Pro      | DALL-E integration          |
| `FileUpload`       | Yes       | Free          | Images, documents           |
| `VoiceInput`       | Yes       | Free          | Voice mode button           |
| `Canvas`           | Yes       | Plus/Pro      | Collaborative editing       |
| `ModelSelection`   | Yes       | Free          | GPT-4o, GPT-4o mini, o1, o3 |
| `ChatHistory`      | Yes       | Free          | Sidebar with conversations  |
| `ChatExport`       | Yes       | Free          | Settings -> Data Controls   |
| `ChatSharing`      | Yes       | Free          | Share chat link             |

## Selectors

### Core Selectors

```typescript
import { selector, Selector } from '../selector';

export const chatGptSelectors = {
  input: selector('[role="textbox"][aria-label*="Chat with ChatGPT"]')
    .withFallback('[data-testid="prompt-textarea"]')
    .withFallback('#prompt-textarea')
    .withFallback('[role="textbox"][aria-label*="Ask"]')
    .withFallback('textarea[placeholder*="Ask anything"]')
    .withFallback('textarea[placeholder*="Message"]')
    .withFallback('[contenteditable="true"][role="textbox"]')
    .withDescription('Main prompt input textarea'),

  submit: selector('[data-testid="send-button"]')
    .withFallback('button[aria-label="Send"]')
    .withFallback('button[data-testid="send-button"]')
    .withDescription('Send message button'),

  stop: selector('[data-testid="stop-button"]')
    .withFallback('button[aria-label="Stop"]')
    .withFallback('button:has-text("Stop")')
    .withDescription('Stop generation button'),

  responseContainer: selector('[data-message-author-role="assistant"]')
    .withFallback('.agent-turn')
    .withDescription('Assistant message container'),

  userMessage: selector('[data-message-author-role="user"]').withDescription('User message'),

  assistantMessage: selector('[data-message-author-role="assistant"]').withDescription(
    'Assistant message',
  ),

  systemMessage: selector('[data-message-author-role="system"]').withDescription('System message'),

  streamingIndicator: selector('[data-testid="stop-button"]').withDescription(
    'Stop button visible = streaming',
  ),
};
```

### Authentication Selectors

```typescript
export const chatGptAuthSelectors = {
  // Logged-in detection
  loggedIn: [
    '[data-testid="profile-button"]',
    'img[alt*="User"]',
    'button[aria-label="Open profile menu"]',
  ],

  // Logged-out detection
  loggedOut: [
    '[data-testid="login-button"]',
    'a[href*="auth"]',
    'button:has-text("Log in")',
    'button:has-text("Sign up")',
  ],

  // Profile page (for verification)
  profileUrl: 'https://chatgpt.com/settings',
  profileIndicator: '[data-testid="settings-page"]',
};
```

### History Selectors

```typescript
export const chatGptHistorySelectors = {
  sidebar: selector('nav[aria-label="Chat history"]')
    .withFallback('.conversation-list')
    .withFallback('[data-testid="chat-history"]')
    .withDescription('Chat history sidebar'),

  chatItem: selector('a[href^="/c/"]')
    .withFallback('[data-testid="conversation-item"]')
    .withDescription('Individual chat item in sidebar'),

  newChat: selector('[data-testid="new-chat-button"]')
    .withFallback('a[href="/"]')
    .withDescription('New chat button'),
};
```

### Feature Selectors

```typescript
export const chatGptFeatureSelectors = {
  // Model selection
  modelSelectorButton: '[data-testid="model-switcher-dropdown-button"]',
  modelOptionPrefix: '[data-testid="model-option-"]',

  // Composer tools menu
  composerPlusButton: '[data-testid="composer-plus-btn"]',

  // Mode toggles
  searchToggle: 'button:has-text("Search")',
  researchToggle: '[role="menuitemradio"]:has-text("Deep research")',
  researchSidebarLink: 'a[href="/deep-research"]',
  agentToggle: 'button:has-text("Agent")',
  canvasButton: 'button:has-text("Canvas")',

  // File upload
  attachButton: 'button[aria-label="Attach"]',
  fileInput: 'input[type="file"]',
};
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

## Implementation

### ChatGptAdapter Class

```typescript
import { Frame } from 'playwright';
import { ChatServiceAdapter, LoginStatus, ChatFeature, ChatSession } from '../base-adapter';
import {
  ChatStreamEvent,
  SubmitOptions,
  ChatResponse,
  ListChatsOptions,
  ChatSummary,
} from '../types';
import {
  chatGptSelectors,
  chatGptAuthSelectors,
  chatGptHistorySelectors,
  chatGptFeatureSelectors,
} from './selectors';
import { ChatError } from '../errors';

export class ChatGptAdapter extends ChatServiceAdapter {
  readonly serviceId = 'chatgpt';
  readonly displayName = 'ChatGPT';
  readonly primaryUrl = 'https://chatgpt.com';

  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.WebSearch,
    ChatFeature.DeepResearch,
    ChatFeature.FileUpload,
    ChatFeature.VoiceInput,
    ChatFeature.ModelSelection,
    ChatFeature.ChatHistory,
    ChatFeature.ChatExport,
    ChatFeature.ChatSharing,
  ]);

  supports(feature: ChatFeature): boolean {
    return ChatGptAdapter.SUPPORTED_FEATURES.has(feature);
  }

  supportedFeatures(): Set<ChatFeature> {
    return new Set(ChatGptAdapter.SUPPORTED_FEATURES);
  }

  availableModels() {
    return [
      {
        id: 'gpt-4o',
        displayName: 'GPT-4o',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'gpt-4o-mini',
        displayName: 'GPT-4o mini',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'o1',
        displayName: 'o1',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: true,
      },
      {
        id: 'o3',
        displayName: 'o3',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: true,
      },
    ];
  }

  // === Selectors ===
  inputSelector() {
    return chatGptSelectors.input;
  }
  submitSelector() {
    return chatGptSelectors.submit;
  }
  stopSelector() {
    return chatGptSelectors.stop;
  }
  responseContainerSelector() {
    return chatGptSelectors.responseContainer;
  }
  messageSelector(role: MessageRole) {
    switch (role) {
      case MessageRole.User:
        return chatGptSelectors.userMessage;
      case MessageRole.Assistant:
        return chatGptSelectors.assistantMessage;
      case MessageRole.System:
        return chatGptSelectors.systemMessage;
    }
  }
  streamingIndicatorSelector() {
    return chatGptSelectors.streamingIndicator;
  }
  sidebarSelector() {
    return chatGptHistorySelectors.sidebar;
  }
  chatItemSelector() {
    return chatGptHistorySelectors.chatItem;
  }
  newChatSelector() {
    return chatGptHistorySelectors.newChat;
  }

  // === Implementation - see milestones below ===
}
```

## Implementation Milestones

### M-ChatGPT-0: Login Verification

**Goal**: Verify that the browser profile is authenticated to ChatGPT.

**Dependencies**: M0.L (Manual Login Setup)

**Implementation**:

1. Navigate to `https://chatgpt.com/settings`
2. Wait for page load (max 10s)
3. Check for logged-in indicators (profile button, settings content)
4. If logged-out indicators found, return `NotAuthenticated` error

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_login_verification`

```typescript
import { test, expect } from '@playwright/test';
import { ChatGptAdapter } from '../src/main/browser-automation/adapters/chatgpt';
import { playwrightManager } from '../src/main/browser-automation/playwright-manager';

test('ChatGPT login verification', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(
    'https://chatgpt.com/settings',
    false,
  );

  const status = await adapter.verifyLogin(webview);

  // Test passes if:
  // - Returns { status: 'authenticated', username } when logged in
  // - Returns { status: 'not_authenticated' } when logged out
  // This test may be skipped in CI if no profile is available

  if (status.status === 'authenticated') {
    console.log(`Logged in as: ${status.username}`);
  } else if (status.status === 'not_authenticated') {
    console.log('Not authenticated - manual login required');
  } else {
    throw new Error(`Unexpected status: ${JSON.stringify(status)}`);
  }

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] `verifyLogin()` returns correct status
- [ ] Timeout after 10s if page doesn't load
- [ ] Works with headless browser

---

### M-ChatGPT-1: Chat History Listing

**Goal**: List available chats from the sidebar.

**Dependencies**: M-ChatGPT-0

**Implementation**:

1. Navigate to `https://chatgpt.com/`
2. Wait for sidebar to load
3. Query all chat items using `chatItemSelector()`
4. Extract chat ID, title, and URL from each item
5. Return list of `ChatSummary`

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_list_chats`

```typescript
test('ChatGPT list chats', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const chats = await adapter.listChats(webview, {});

  // Test assertions:
  // - Returns ChatSummary[] (may be empty for new accounts)
  // - Each chat has valid ID (extracted from URL)
  // - Each chat has URL matching pattern /c/{uuid}

  for (const chat of chats) {
    expect(chat.id).toBeTruthy();
    expect(chat.url).toMatch(/\/c\//);
    console.log(`Chat: ${chat.id} - ${chat.title}`);
  }

  await playwrightManager.shutdown();
});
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

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_load_chat_messages`

```typescript
test('ChatGPT load chat messages', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  // First get a chat from history
  const chats = await adapter.listChats(webview, { limit: 1 });
  const chat = chats[0];
  expect(chat).toBeDefined();

  // Load the chat
  const session = await adapter.loadChat(webview, chat.id);
  const messages = session.messages();

  // Test assertions:
  // - Returns ChatMessage[] with at least 2 messages (user + assistant)
  // - Messages have correct roles
  // - Messages have non-empty content

  expect(messages.length).toBeGreaterThanOrEqual(2);

  const roles = messages.map(m => m.role);
  expect(roles).toContain(MessageRole.User);
  expect(roles).toContain(MessageRole.Assistant);

  for (const msg of messages) {
    expect(msg.content).toBeTruthy();
  }

  await playwrightManager.shutdown();
});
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

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_new_chat`

```typescript
test('ChatGPT new chat', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  // Create new chat
  const session = await adapter.newChat(webview);

  // Test assertions:
  // - Returns ChatSession
  // - Input field is empty and focused
  // - No messages in chat

  const messages = session.messages();
  expect(messages).toHaveLength(0);

  // Verify input is ready
  const input = await chatGptSelectors.input.findOn(webview);
  expect(input).not.toBeNull();

  await playwrightManager.shutdown();
});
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

1. Type prompt into input field
2. Click send button
3. Wait for streaming to complete (stop button disappears)
4. Extract response text

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_submit_prompt`

```typescript
test('ChatGPT submit prompt', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  // Create new chat
  await adapter.newChat(webview);

  // Submit a simple prompt
  const response = await adapter.submitAndWait(
    webview,
    'What is 2 + 2? Reply with just the number.',
    {},
  );

  // Test assertions:
  // - Returns ChatResponse
  // - Response contains "4"
  // - Response is not empty

  expect(response.content).toBeTruthy();
  expect(response.content).toContain('4');

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Types prompt into input
- [ ] Clicks send button
- [ ] Waits for response completion
- [ ] Extracts response text correctly
- [ ] Handles timeout gracefully

---

### M-ChatGPT-5: Streaming Observation

**Goal**: Observe streaming response token-by-token.

**Dependencies**: M-ChatGPT-4

**Implementation**:

1. Set up DOM mutation observer
2. Submit prompt
3. Yield `ChatStreamEvent` with `event: 'text_delta'` for each text mutation
4. Yield `ChatStreamEvent` with `event: 'completed'` when stop button disappears

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_streaming`

```typescript
test('ChatGPT streaming', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  await adapter.newChat(webview);

  // Submit prompt and collect stream events
  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.submitPrompt(
    webview,
    'Count from 1 to 5, one number per line.',
    {},
  )) {
    events.push(event);
  }

  // Test assertions:
  // - Received started event
  // - Received multiple text_delta events
  // - Received completed event
  // - TextDeltas concatenate to valid response

  expect(events.some(e => e.event === 'started')).toBe(true);
  expect(events.some(e => e.event === 'completed')).toBe(true);

  const textDeltaCount = events.filter(e => e.event === 'text_delta').length;
  expect(textDeltaCount).toBeGreaterThan(1);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Yields started event
- [ ] Yields text_delta events during generation
- [ ] Yields completed event when done
- [ ] Stream can be collected into full response

---

### M-ChatGPT-6: Model Selection

**Goal**: Change the active model.

**Dependencies**: M-ChatGPT-0

**Implementation**:

1. Click model selector button
2. Wait for dropdown to open
3. Click desired model option
4. Verify model changed

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_model_selection`

```typescript
test('ChatGPT model selection', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  // Get available models
  const models = adapter.availableModels();
  expect(models.length).toBeGreaterThan(0);

  // Get current model
  const original = await adapter.currentModel(webview);

  // Select a different model (if available)
  if (models.length > 1) {
    const target = models.find(m => m.id !== original);
    expect(target).toBeDefined();

    await adapter.selectModel(webview, target!.id);

    const current = await adapter.currentModel(webview);
    expect(current).toBe(target!.id);
  }

  await playwrightManager.shutdown();
});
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

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_web_search`

```typescript
test('ChatGPT web search', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  await adapter.newChat(webview);

  // Enable search
  await adapter.setWebSearch(webview, true);

  // Submit a query that benefits from search
  const response = await adapter.submitAndWait(
    webview,
    'What is the current weather in San Francisco?',
    {},
  );

  // Response should contain citations or search indicators
  // Note: This test verifies the toggle works, not search quality
  expect(response.content).toBeTruthy();

  await playwrightManager.shutdown();
});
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

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_agent_mode`

```typescript
test.skip('ChatGPT agent mode (requires Plus/Pro)', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  if (!adapter.supports(ChatFeature.AgentMode)) {
    console.log('Agent mode not available on this account');
    return;
  }

  // Get ChatGPT-specific interface
  const chatgpt = adapter as ChatGptService;

  await chatgpt.setAgentMode(webview, true);

  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.submitPrompt(
    webview,
    "Create a simple Python script that prints 'Hello, World!'",
    {},
  )) {
    events.push(event);
  }

  // Should see tool calls for code execution
  const hasToolCalls = events.some(e => e.event === 'tool_call_start');
  // Note: May not always trigger tools depending on task

  await playwrightManager.shutdown();
});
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

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_deep_research`

```typescript
test.skip('ChatGPT deep research (requires Plus/Pro)', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  if (!adapter.supports(ChatFeature.DeepResearch)) {
    console.log('Deep research not available on this account');
    return;
  }

  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.startDeepResearch(
    webview,
    'What are the latest developments in quantum computing in 2025?',
    {},
  )) {
    events.push(event);
  }

  // Should see research-specific events
  const hasPlan = events.some(e => e.event === 'research_plan_created');
  const hasSources = events.some(e => e.event === 'research_source');

  expect(hasPlan || hasSources).toBe(true);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Detects deep research availability
- [ ] Activates research mode
- [ ] Yields research plan events
- [ ] Yields source citation events

---

### M-ChatGPT-10: Chat Export

**Goal**: Trigger chat export via settings.

**Dependencies**: M-ChatGPT-0

**Implementation**:

1. Navigate to Settings -> Data Controls
2. Click export button
3. Verify export was triggered (confirmation message)

**Test**: `chatgpt-adapter.spec.ts::test_chatgpt_export_trigger`

```typescript
test('ChatGPT export trigger', async () => {
  const adapter = new ChatGptAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  // Navigate to export page
  await webview.goto('https://chatgpt.com/settings/DataControls');

  // Find and verify export button exists
  const exportButton = await webview.$('button:has-text("Export")');
  expect(exportButton).not.toBeNull();

  // Note: We don't actually click to avoid sending emails
  // Just verify the functionality is accessible

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Navigates to export settings
- [ ] Locates export button
- [ ] (Optional) Triggers export

## ChatGPT-Specific Service Interface

```typescript
export interface ChatGptService extends ChatServiceAdapter {
  setAgentMode(frame: Frame, enabled: boolean): Promise<void>;
  openCanvas(frame: Frame): Promise<void>;
  openCodex(frame: Frame): Promise<void>;
  listGpts(frame: Frame): Promise<GptInfo[]>;
  selectGpt(frame: Frame, gptId: string): Promise<void>;
}

// Implementation in ChatGptAdapter
export class ChatGptAdapter extends ChatServiceAdapter implements ChatGptService {
  async setAgentMode(frame: Frame, enabled: boolean): Promise<void> {
    const toggle = await frame.$(chatGptFeatureSelectors.agentToggle);
    if (!toggle) throw ChatError.elementNotFound('Agent toggle');

    const isActive = await toggle.evaluate(el => el.getAttribute('aria-pressed') === 'true');
    if (isActive !== enabled) {
      await toggle.click();
    }
  }

  async openCanvas(frame: Frame): Promise<void> {
    const button = await frame.$(chatGptFeatureSelectors.canvasButton);
    if (button) await button.click();
  }

  async openCodex(frame: Frame): Promise<void> {
    await frame.goto('https://chatgpt.com/codex');
    await frame.waitForLoadState('domcontentloaded');
  }

  async listGpts(frame: Frame): Promise<GptInfo[]> {
    // Navigate to GPT store and scrape available GPTs
    // Implementation...
    return [];
  }

  async selectGpt(frame: Frame, gptId: string): Promise<void> {
    await frame.goto(`https://chatgpt.com/g/${gptId}`);
    await frame.waitForLoadState('domcontentloaded');
  }
}
```

## Milestone Dependency Graph

```
M-ChatGPT-0 (Login Verification)
    |
    +---> M-ChatGPT-1 (Chat History Listing)
    |        |
    |        +---> M-ChatGPT-2 (Load Chat Messages)
    |
    +---> M-ChatGPT-3 (New Chat Creation)
    |        |
    |        +---> M-ChatGPT-4 (Prompt Submission)
    |                 |
    |                 +---> M-ChatGPT-5 (Streaming Observation)
    |                 |        |
    |                 |        +---> M-ChatGPT-8 (Agent Mode)
    |                 |        |
    |                 |        +---> M-ChatGPT-9 (Deep Research)
    |                 |
    |                 +---> M-ChatGPT-7 (Web Search Toggle)
    |
    +---> M-ChatGPT-6 (Model Selection)
    |
    +---> M-ChatGPT-10 (Chat Export)
```

## Maildir Export Advanced Features

The following advanced features extend the Maildir-based chat export system. See [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) for detailed specifications.

### M-ChatGPT-Export-Incr: Incremental Updates

**Applicable**: ✅ Yes

**Requirements**:

- Track `messageCount` and `lastSyncedAt` in Maildir metadata
- Detect new messages in existing chats
- Detect new chat threads
- Support `--incremental` flag in chat-sync.ts

**References**: Phase 4 (M-Export-Incr-0 through M-Export-Incr-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-ChatGPT-Export-Files: File Attachments

**Applicable**: ✅ Yes (FileUpload feature supported)

**Requirements**:

- Download images, PDFs, documents from chat messages
- Store in `attachments/{chatid}/` subdirectory
- Include attachment metadata (filename, path, type, size, URL) in JSON
- Handle inline images and file references

**References**: Phase 5 (M-Export-Files-0 through M-Export-Files-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-ChatGPT-Export-Canvas: Canvas Documents

**Applicable**: ✅ Yes (Canvas feature supported)

**Requirements**:

- Detect Canvas documents in chat responses
- Extract Canvas content and metadata
- Store in `canvas/{chatid}/` subdirectory with version history
- Link Canvas documents to messages in JSON metadata
- Support collaborative edits tracking

**References**: Phase 6 (M-Export-Canvas-0 through M-Export-Canvas-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**ChatGPT-Specific Notes**:

- Canvas is available for Plus/Pro users
- Canvas allows side-by-side editing
- Track Canvas revisions as separate versions

---

### M-ChatGPT-Export-Thoughts: Extended Thinking & Sources

**Applicable**: ✅ Yes (ExtendedThinking feature for o1/o3 models)

**Requirements**:

- Extract agent reasoning/thinking content
- Extract source citations and references
- Map to email headers (X-Reasoning, X-Sources, X-Tool-Use)
- Include search queries and tool calls in metadata

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**ChatGPT-Specific Notes**:

- Extended thinking available for o1/o3 models (Plus/Pro)
- Thinking process may be shown in expandable sections
- Web search citations available when search is enabled

---

### M-ChatGPT-Export-Branches: Message Edit Branches

**Applicable**: ✅ Yes (message editing supported)

**Requirements**:

- Track message edit history
- Implement email threading model (Message-ID, In-Reply-To, References)
- Store each message version as separate .eml file
- Create index.json with conversation tree structure
- Support multi-level branching

**References**: Phase 8 (M-Export-Branches-0 through M-Export-Branches-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**ChatGPT-Specific Notes**:

- ChatGPT allows editing both user and assistant messages
- Edits create conversation branches
- Multiple branches can coexist in single chat

---

### M-ChatGPT-Export-Apps: Apps/Connectors Integration Tracking

**Applicable**: ✅ Yes (Apps formerly called Connectors/Plugins)

**Requirements**:

- Detect which apps were enabled for conversation
- Track @-mentions that triggered app activation
- Capture automatic app selection by ChatGPT
- Extract app invocations and responses
- Store app metadata in X-headers

**App Activation Detection**:

**Auto-selection** (2026):

- ChatGPT automatically decides when to use apps based on question
- No explicit user action required
- Must detect from response context

**@-mention activation**:

- User explicitly invokes app: "@Google Drive find my presentation"
- Look for @-mentions in user messages
- Track which app was mentioned

**Tools menu**:

- User manually adds app from tools dropdown
- May show in UI as "enabled for this conversation"

**App Usage Extraction**:

```typescript
interface AppUsage {
  appName: string; // e.g., "Google Drive", "Slack", "Wolfram"
  activationType: 'auto' | 'mention' | 'manual';
  firstUsedAt: string; // ISO timestamp
  invocations: AppInvocation[];
}

interface AppInvocation {
  timestamp: string;
  query?: string; // User query that triggered app
  result?: unknown; // Data returned by app
  error?: string;
}
```

**Export Format**:

Maildir X-headers:

```
X-ChatGPT-Apps: GoogleDrive(auto),Slack(mention),Wolfram(manual)
X-ChatGPT-App-Invocations: 7
```

App invocations stored as structured data in message metadata or separate `apps.json` file.

**UI Indicators**:

- Look for app badges/icons in messages
- "Used X app" notifications in conversation
- App results embedded in responses (e.g., charts, data tables)
- @-mentions in user message text

**Evolution Note** (2026):

- December 17, 2025: "Connectors" renamed to "Apps"
- "Apps" includes both interactive UI and connectors for search/reference
- No longer need to manually enable for each chat (auto-selection)
- Auto-selection improved to pick most relevant app based on question

**Current Limitations**:

- Apps only work at individual level (not yet in Shared Projects)
- Soon to be available in Projects and GPTs

**Test Cases**:

```bash
# Test auto-selection:
# Ask "What's in my Google Drive?" without @-mention
# Verify export captures GoogleDrive app was auto-selected

# Test @-mention:
# Send "@Slack find messages about project X"
# Verify export captures Slack app with mention activation

# Test manual:
# Use tools menu to enable Wolfram
# Ask math question
# Verify export captures Wolfram usage
```

**References**:

- [ChatGPT Apps Help Center](https://help.openai.com/en/articles/11487775-connectors-in-chatgpt)
- [More ways to work with your team and tools](https://openai.com/index/more-ways-to-work-with-your-team/)
- [ChatGPT Business Release Notes](https://help.openai.com/en/articles/11391654-chatgpt-business-release-notes)

**ChatGPT-Specific Notes**:

- Apps available across Free, Plus, Pro, Team tiers (app availability varies)
- Auto-selection significantly improved in 2026
- @-mentions provide explicit control
- Apps persist within conversation once activated
- Some apps provide interactive UI elements in chat
- Projects support coming soon (not yet available)

---

### M-ChatGPT-Export-Projects: Project/Workspace Organization

**Applicable**: ✅ Yes (All tiers - Free, Plus, Pro, Go)

**Requirements**:

- Detect if chat belongs to a project
- Extract project metadata (name, custom instructions, files)
- Track when chat was moved to project (if applicable)
- Determine if project is shared
- Store project association in X-headers

**Project Detection**:

- Check for project folder structure in UI
- Identify project name and ID
- Detect if chat is in shared project
- Track project visibility (personal vs. shared)

**Project Metadata Extraction**:

```typescript
interface ChatGPTProjectInfo {
  projectId: string;
  projectName: string;
  projectDescription?: string;
  customInstructions?: string;
  sharedWith?: string[]; // List of users/teams (for shared projects)
  isShared: boolean;
  createdAt?: string;
  movedToProjectAt?: string; // Timestamp when chat was moved
}
```

**Export Format**:

Maildir X-headers:

```
X-Project-ID: proj_xyz789
X-Project-Name: Marketing Campaign 2026
X-Project-Custom-Instructions: Use brand voice guide; include metrics
X-Project-Shared: true
X-Moved-To-Project-At: 2026-01-22T10:15:00Z
```

Project metadata stored as `project-info.json` file alongside chat export.

**UI Indicators**:

- Project folder structure in sidebar
- Chat appears inside project folder
- Shared project icon/badge
- Project name displayed in chat header (if assigned)

**Moving Chats**:

- **Drag-and-drop**: Drag chat from main list into project folder
- **Inheritance**: Moved chat inherits project's custom instructions and context (including files)
- **Visibility change**: Chat moved to shared project no longer appears outside project
- **Renaming**: Can rename chat title when organizing for better discoverability

**Project Sharing** (Oct 22, 2025):

- Available to all users: Free, Plus, Pro, Go (web, iOS, Android)
- Shared chats inherit project instructions/context
- Members can move their existing chats into shared projects

**Test Cases**:

```bash
# Create chat within project
# Verify export captures project ID, name, and custom instructions

# Drag-and-drop chat into project
# Verify export captures move timestamp and inheritance

# Test shared project
# Verify export captures sharing status and participants

# Test chat renaming during organization
# Verify new title captured in export
```

**References**:

- [Projects in ChatGPT Help Center](https://help.openai.com/en/articles/10169521-using-projects-in-chatgpt)
- [Projects - OpenAI Academy](https://academy.openai.com/public/clubs/work-users-ynjqu/resources/projects)
- [Use ChatGPT Projects to Organize AI Workflows](https://www.theaienterprise.io/p/use-chatgpt-projects-to-organize-your-ai-workflows)

**ChatGPT-Specific Notes**:

- All tiers have access (Free, Plus, Pro, Go)
- Projects available on web, iOS, and Android
- Drag-and-drop is primary method for moving chats
- Moved chats inherit project instructions/files retroactively
- Shared projects launched Oct 22, 2025
- Apps support in Projects "coming soon" (not yet available as of Dec 2025)
- Chat visibility changes when moved to shared project (no longer in personal history)

---

## References

- [ChatServiceAdapter.design.md](./ChatServiceAdapter.design.md) - Shared interface design
- [Active work](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) - LEGACY-M10
- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) - Advanced export features
- [OpenAI Platform](https://platform.openai.com/docs) - API documentation (for reference)

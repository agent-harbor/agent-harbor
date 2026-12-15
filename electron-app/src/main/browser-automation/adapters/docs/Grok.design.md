# Grok Adapter Design Document

## Historical scope

> Design snapshot at `61cf092f1f`. The [migration inventory](../../../../../../docs/archive/milestone-status/adapters.md#grok) links to the active plan.
> Treat the code, UI observations and acceptance checklists below as historical evidence.

## Service Overview

| Property       | Value               |
| -------------- | ------------------- |
| Service ID     | `grok`              |
| Display Name   | Grok                |
| Primary URL    | `https://grok.com`  |
| Authentication | X (Twitter) Account |
| Guest Access   | Limited             |

## Live UI state (observed 2026-12-02)

Probed with profile `claude-minted` (signed in to grok.com as personal account A) through
`ah browser run-script`.

| Element            | 2026-12-02 DOM                                                                                                                                             |
| ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Composer           | `div.tiptap.ProseMirror[role=textbox][contenteditable]` labelled **"Message Grok"** (was "Ask Grok anything")                                              |
| Send               | `button[type=submit][aria-label="Send"]` (was "Submit")                                                                                                    |
| Transcript         | `[role=log][data-testid="chat-transcript-scroller"]` › rows `[data-plane-row]`                                                                             |
| User turn          | `[role=article][data-testid="user-message"]`                                                                                                               |
| Answer             | `[role=article][data-testid="assistant-message"]` › `[data-response-markdown="true"]` (the `.response-content-markdown` class is gone)                     |
| Models             | `button[aria-label^="Model:"]` ("Model: Auto") › `menuitemcheckbox` Auto · Fast · Expert · Heavy · Build                                                   |
| DeepSearch / Think | **no toggle** in the composer, the model menu, or the attach menu (`[data-testid="attach-button"]`: Upload a file, Projects, Skills, Add connector, Files) |
| Private chat       | `button[aria-label="Switch to Private Chat"]`                                                                                                              |

**Why `--instant` timed out.** The reply was never read: the answer body lost its
`.response-content-markdown` class. **Why `--deep-think` failed.** The composer label
changed. **Why `--deep-research` failed.** The DeepSearch toggle no longer exists.

**Mapping (2026-12-02).** `instant` → Fast, `think` → Expert, `xthink` → Expert,
`deep-think` → Heavy (Expert when Heavy is missing or disabled, reported).
`--deep-research` uses DeepSearch where it still exists and otherwise the Heavy model,
reported as a `not_offered` notice. `--incognito` does not yet switch Grok to a private
chat (no URL form; the button above would have to be clicked).

**Live checks (2026-12-02, development build, `ah ask --incognito` from the checkout).**
`--instant`: "PONG" in 8.6 s (it timed out before the fix). `--deep-think`: "PONG" on the
Heavy model. Deep research was not run live.

## Supported Features

| Feature            | Supported | Tier Required | Notes                         |
| ------------------ | --------- | ------------- | ----------------------------- |
| `ExtendedThinking` | Yes       | Free          | Think Mode toggle             |
| `DeepResearch`     | Yes       | Free          | DeepSearch feature            |
| `AgentMode`        | No        | -             | Not a native feature          |
| `WebSearch`        | Yes       | Free          | Integrated (real-time X data) |
| `CodeExecution`    | Yes       | Premium       | Grok Studio                   |
| `ImageGeneration`  | Yes       | Premium       | Grok Imagine                  |
| `VideoGeneration`  | Yes       | Premium       | Grok Imagine                  |
| `FileUpload`       | Yes       | Free          | Images, documents             |
| `VoiceInput`       | Yes       | Free          | Voice mode button             |
| `Artifacts`        | No        | -             | Not supported                 |
| `Canvas`           | No        | -             | Not supported                 |
| `ModelSelection`   | Yes       | Free          | Auto, Grok 2/3/4              |
| `ChatHistory`      | Yes       | Free          | Requires sign-in              |
| `ChatExport`       | No        | -             | Not directly supported        |
| `ChatSharing`      | No        | -             | Not directly supported        |

## Unique Features

### Think Mode

Grok's reasoning mode ("quasarflux"):

- Toggle for extended reasoning
- Shows step-by-step thinking process
- Uses special "thinking tokens"
- Smooth transition between fast/deep reasoning

### DeepSearch

Comprehensive web search:

- Multi-source search
- Source citations
- Real-time X/Twitter data integration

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

```typescript
import { selector, Selector } from '../selector';

export const grokSelectors = {
  input: selector('div[role="textbox"][aria-label="Ask Grok anything"]')
    .withFallback('[contenteditable="true"]')
    .withDescription('Main prompt input'),

  submit: selector('button[aria-label="Submit"]').withDescription('Submit message button'),

  stop: selector('button[aria-label="Stop"]').withDescription('Stop generation button'),

  responseContainer: selector('[data-message-role="assistant"]')
    .withFallback('.grok-response')
    .withDescription('Grok response container'),

  userMessage: selector('[data-message-role="user"]').withDescription('User message'),

  assistantMessage: selector('[data-message-role="assistant"]').withDescription(
    'Assistant message',
  ),
};
```

### Authentication Selectors

```typescript
export const grokAuthSelectors = {
  // Logged-in detection (X profile image)
  loggedIn: ['img[src*="pbs.twimg.com"]', '[data-testid="user-avatar"]'],

  // Logged-out detection
  loggedOut: ['a[href="/sign-in"]', 'a[href="/sign-up"]'],

  signInUrl: 'https://grok.com/sign-in',
};
```

### Feature Selectors

```typescript
export const grokFeatureSelectors = {
  // Model selection
  modelSelect: 'button[aria-label="Model select"]',

  // Think Mode
  thinkModeToggle: 'button[aria-label="Think mode"]',
  thinkingIndicator: '[data-testid="thinking-indicator"]',
  thinkingContent: '[data-testid="thinking-content"]',

  // DeepSearch
  deepsearchToggle: 'button[aria-label="DeepSearch"]',
  searchSources: '[data-testid="search-sources"]',

  // Imagine
  imagineButton: 'a[href="/imagine"]',

  // Voice
  voiceModeButton: 'button[aria-label="Enter voice mode"]',

  // Settings
  settingsButton: 'button[aria-label="Settings"]',

  // Upload
  attachButton: 'button[aria-label="Attach"]',
};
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

## Implementation

### GrokAdapter Class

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
} from '../types';
import { grokSelectors, grokAuthSelectors, grokFeatureSelectors } from './selectors';
import { ChatError } from '../errors';

export class GrokAdapter extends ChatServiceAdapter {
  readonly serviceId = 'grok';
  readonly displayName = 'Grok';
  readonly primaryUrl = 'https://grok.com';

  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.ExtendedThinking, // Think Mode - free
    ChatFeature.DeepResearch, // DeepSearch - free
    ChatFeature.WebSearch,
    ChatFeature.FileUpload,
    ChatFeature.VoiceInput,
    ChatFeature.ModelSelection,
    ChatFeature.ChatHistory,
    // Premium features - detected dynamically
    // ChatFeature.CodeExecution,
    // ChatFeature.ImageGeneration,
    // ChatFeature.VideoGeneration,
  ]);

  supports(feature: ChatFeature): boolean {
    return GrokAdapter.SUPPORTED_FEATURES.has(feature);
  }

  supportedFeatures(): Set<ChatFeature> {
    return new Set(GrokAdapter.SUPPORTED_FEATURES);
  }

  availableModels() {
    return [
      {
        id: 'auto',
        displayName: 'Auto',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'grok-2',
        displayName: 'Grok 2',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'grok-3',
        displayName: 'Grok 3',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'grok-4',
        displayName: 'Grok 4',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: true,
      },
    ];
  }

  // === Selectors ===
  inputSelector() {
    return grokSelectors.input;
  }
  submitSelector() {
    return grokSelectors.submit;
  }
  stopSelector() {
    return grokSelectors.stop;
  }
  responseContainerSelector() {
    return grokSelectors.responseContainer;
  }
  messageSelector(role: MessageRole) {
    switch (role) {
      case MessageRole.User:
        return grokSelectors.userMessage;
      case MessageRole.Assistant:
        return grokSelectors.assistantMessage;
      case MessageRole.System:
        return selector('[data-message-role="system"]');
    }
  }
  streamingIndicatorSelector() {
    return grokSelectors.stop;
  }
  sidebarSelector() {
    return selector('[data-testid="conversation-list"]');
  }
  chatItemSelector() {
    return selector('a[href^="/chat/"]');
  }
  newChatSelector() {
    return selector('[data-testid="new-chat-button"]');
  }

  // === Implementation - see milestones below ===
}
```

## Implementation Milestones

### M-Grok-0: Login Verification

**Goal**: Verify that the browser profile is authenticated to Grok.

**Dependencies**: M0.L (Manual Login Setup)

**Test**: `grok-adapter.spec.ts::test_grok_login_verification`

```typescript
import { test, expect } from '@playwright/test';
import { GrokAdapter } from '../src/main/browser-automation/adapters/grok';
import { playwrightManager } from '../src/main/browser-automation/playwright-manager';

test('Grok login verification', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const status = await adapter.verifyLogin(webview);
  // Check for X profile avatar or sign-in links

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Detects authenticated state (X profile image)
- [ ] Detects unauthenticated state
- [ ] Handles timeout gracefully

---

### M-Grok-1: Chat History Listing

**Goal**: List available chats from the sidebar.

**Dependencies**: M-Grok-0

**Test**: `grok-adapter.spec.ts::test_grok_list_chats`

```typescript
test('Grok list chats', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const chats = await adapter.listChats(webview, {});
  for (const chat of chats) {
    console.log(`Chat: ${chat.id} - ${chat.title}`);
  }

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Returns list of chats
- [ ] Extracts chat ID from URL

---

### M-Grok-2: Load Chat Messages

**Goal**: Load and enumerate messages from a specific chat.

**Dependencies**: M-Grok-1

**Test**: `grok-adapter.spec.ts::test_grok_load_chat_messages`

```typescript
test('Grok load chat messages', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const chats = await adapter.listChats(webview, { limit: 1 });
  if (chats.length > 0) {
    const session = await adapter.loadChat(webview, chats[0].id);
    expect(session.messages().length).toBeGreaterThan(0);
  }

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Navigates to chat
- [ ] Extracts messages
- [ ] Identifies roles correctly

---

### M-Grok-3: New Chat Creation

**Goal**: Create a new chat session.

**Dependencies**: M-Grok-0

**Test**: `grok-adapter.spec.ts::test_grok_new_chat`

```typescript
test('Grok new chat', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const session = await adapter.newChat(webview);
  expect(session.messages()).toHaveLength(0);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Creates new chat
- [ ] Input is ready

---

### M-Grok-4: Prompt Submission

**Goal**: Submit a prompt and wait for response.

**Dependencies**: M-Grok-3

**Test**: `grok-adapter.spec.ts::test_grok_submit_prompt`

```typescript
test('Grok submit prompt', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  await adapter.newChat(webview);
  const response = await adapter.submitAndWait(webview, 'What is 2+2?', {});
  expect(response.content).toContain('4');

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Types prompt
- [ ] Submits successfully
- [ ] Waits for completion

---

### M-Grok-5: Streaming Observation

**Goal**: Observe streaming response events.

**Dependencies**: M-Grok-4

**Test**: `grok-adapter.spec.ts::test_grok_streaming`

```typescript
test('Grok streaming', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  await adapter.newChat(webview);
  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.submitPrompt(webview, 'Count 1 to 5', {})) {
    events.push(event);
  }

  expect(events.some(e => e.event === 'started')).toBe(true);
  expect(events.some(e => e.event === 'completed')).toBe(true);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Yields started event
- [ ] Yields text_delta events
- [ ] Yields completed event

---

### M-Grok-6: Model Selection

**Goal**: Change the active model.

**Dependencies**: M-Grok-0

**Test**: `grok-adapter.spec.ts::test_grok_model_selection`

```typescript
test('Grok model selection', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const models = adapter.availableModels();
  console.log(`Available models: ${JSON.stringify(models)}`);

  if (models.length > 1) {
    await adapter.selectModel(webview, models[0].id);
  }

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Opens model selector
- [ ] Selects model

---

### M-Grok-7: Think Mode

**Goal**: Enable Think Mode and observe thinking events.

**Dependencies**: M-Grok-5

**Test**: `grok-adapter.spec.ts::test_grok_think_mode`

```typescript
test('Grok think mode', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const grok = adapter as GrokService;

  // Enable Think Mode
  await grok.setThinkMode(webview, true);

  await adapter.newChat(webview);
  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.submitPrompt(
    webview,
    'Solve this step by step: What is 15% of 240?',
    {},
  )) {
    events.push(event);
  }

  // Should have thinking events
  const hasThinking = events.some(e => e.event === 'thinking_delta');
  console.log(`Has thinking events: ${hasThinking}`);

  // Get thinking content
  const thinking = await grok.getThinkingContent(webview);
  console.log(`Thinking content: ${thinking}`);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Enables Think Mode
- [ ] Yields thinking_delta events
- [ ] Extracts thinking content

---

### M-Grok-8: DeepSearch

**Goal**: Use DeepSearch for comprehensive web search.

**Dependencies**: M-Grok-5

**Test**: `grok-adapter.spec.ts::test_grok_deepsearch`

```typescript
test('Grok DeepSearch', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const grok = adapter as GrokService;

  // Enable DeepSearch
  await grok.setDeepsearch(webview, true);

  await adapter.newChat(webview);
  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.submitPrompt(
    webview,
    'What are the latest news about AI in 2025?',
    {},
  )) {
    events.push(event);
  }

  // Should have citation events
  const hasCitations = events.some(e => e.event === 'citation');
  console.log(`Has citations: ${hasCitations}`);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Enables DeepSearch
- [ ] Yields citation events
- [ ] Shows search sources

---

### M-Grok-9: Grok Imagine (Premium)

**Goal**: Generate images with Grok Imagine.

**Dependencies**: M-Grok-0, Premium subscription

**Test**: `grok-adapter.spec.ts::test_grok_imagine`

```typescript
test.skip('Grok Imagine (requires Premium)', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  if (!adapter.supports(ChatFeature.ImageGeneration)) {
    return;
  }

  const grok = adapter as GrokService;

  await grok.openImagine(webview);

  const images = await grok.generateImage(webview, 'A futuristic city with flying cars', {});

  expect(images.length).toBeGreaterThan(0);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Opens Imagine interface
- [ ] Generates images
- [ ] Returns image URLs

---

### M-Grok-10: Real-Time X Data

**Goal**: Query with real-time X/Twitter data.

**Dependencies**: M-Grok-4

**Test**: `grok-adapter.spec.ts::test_grok_realtime_data`

```typescript
test('Grok real-time X data', async () => {
  const adapter = new GrokAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const grok = adapter as GrokService;

  // Enable real-time X data (usually on by default)
  await grok.setRealtimeData(webview, true);

  await adapter.newChat(webview);
  const response = await adapter.submitAndWait(webview, "What's trending on X right now?", {});

  // Response should contain recent X/Twitter references
  expect(response.content).toBeTruthy();

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Enables real-time data
- [ ] Response includes X content

## Grok-Specific Service Interface

```typescript
export interface GrokImageOptions {
  count?: number;
  style?: string;
  aspectRatio?: string;
}

export interface GeneratedImage {
  url: string;
  prompt: string;
  revisedPrompt?: string;
}

export interface GrokService extends ChatServiceAdapter {
  /** Enable Think Mode for extended reasoning */
  setThinkMode(frame: Frame, enabled: boolean): Promise<void>;

  /** Enable DeepSearch for comprehensive web search */
  setDeepsearch(frame: Frame, enabled: boolean): Promise<void>;

  /** Get thinking content from last response */
  getThinkingContent(frame: Frame): Promise<string | null>;

  /** Enable Imagine mode for image/video generation */
  openImagine(frame: Frame): Promise<void>;

  /** Generate image with Grok Imagine */
  generateImage(
    frame: Frame,
    prompt: string,
    options?: GrokImageOptions,
  ): Promise<GeneratedImage[]>;

  /** Access real-time X/Twitter data in response */
  setRealtimeData(frame: Frame, enabled: boolean): Promise<void>;
}

// Implementation
export class GrokAdapter extends ChatServiceAdapter implements GrokService {
  async setThinkMode(frame: Frame, enabled: boolean): Promise<void> {
    const toggle = await frame.$(grokFeatureSelectors.thinkModeToggle);
    if (!toggle) throw ChatError.elementNotFound('Think mode toggle');

    const isActive = await toggle.evaluate(el => el.getAttribute('aria-pressed') === 'true');
    if (isActive !== enabled) {
      await toggle.click();
    }
  }

  async setDeepsearch(frame: Frame, enabled: boolean): Promise<void> {
    const toggle = await frame.$(grokFeatureSelectors.deepsearchToggle);
    if (!toggle) throw ChatError.elementNotFound('DeepSearch toggle');

    const isActive = await toggle.evaluate(el => el.getAttribute('aria-pressed') === 'true');
    if (isActive !== enabled) {
      await toggle.click();
    }
  }

  async getThinkingContent(frame: Frame): Promise<string | null> {
    const thinking = await frame.$(grokFeatureSelectors.thinkingContent);
    if (!thinking) return null;
    return await thinking.textContent();
  }

  async openImagine(frame: Frame): Promise<void> {
    await frame.goto('https://grok.com/imagine');
    await frame.waitForLoadState('domcontentloaded');
  }

  async generateImage(
    frame: Frame,
    prompt: string,
    options?: GrokImageOptions,
  ): Promise<GeneratedImage[]> {
    // Implementation...
    return [];
  }

  async setRealtimeData(frame: Frame, enabled: boolean): Promise<void> {
    // Toggle real-time X data integration
    // Implementation...
  }
}
```

## Milestone Dependency Graph

```
M-Grok-0 (Login Verification)
    |
    +---> M-Grok-1 (Chat History)
    |        |
    |        +---> M-Grok-2 (Load Messages)
    |
    +---> M-Grok-3 (New Chat)
    |        |
    |        +---> M-Grok-4 (Prompt Submission)
    |                 |
    |                 +---> M-Grok-5 (Streaming)
    |                 |        |
    |                 |        +---> M-Grok-7 (Think Mode)
    |                 |        |
    |                 |        +---> M-Grok-8 (DeepSearch)
    |                 |
    |                 +---> M-Grok-10 (Real-Time X Data)
    |
    +---> M-Grok-6 (Model Selection)
    |
    +---> M-Grok-9 (Grok Imagine)
```

## Maildir Export Advanced Features

The following advanced features extend the Maildir-based chat export system. See [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) for detailed specifications.

### M-Grok-Export-Incr: Incremental Updates

**Applicable**: ✅ Yes

**Requirements**:

- Track `messageCount` and `lastSyncedAt` in Maildir metadata
- Detect new messages in existing conversations
- Detect new conversation threads
- Support `--incremental` flag in chat-sync.ts

**References**: Phase 4 (M-Export-Incr-0 through M-Export-Incr-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Grok-Export-Files: File Attachments

**Applicable**: ✅ Yes (FileUpload feature supported)

**Requirements**:

- Download images, PDFs, documents from conversation messages
- Store in `attachments/{chatid}/` subdirectory
- Include attachment metadata (filename, path, type, size, URL) in JSON
- Handle inline images and document references

**References**: Phase 5 (M-Export-Files-0 through M-Export-Files-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Grok-Export-Canvas: Canvas/Artifacts

**Applicable**: ❌ No (Grok does not have Canvas or Artifacts features)

**References**: Phase 6 (M-Export-Canvas-0 through M-Export-Canvas-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Grok-Export-Thoughts: Think Mode & DeepSearch Sources

**Applicable**: ✅ Yes (ExtendedThinking and DeepResearch features)

**Requirements**:

- Extract Think Mode reasoning content ("quasarflux" thinking)
- Extract DeepSearch source citations
- Extract real-time X/Twitter data references
- Map to email headers (X-Reasoning, X-Sources, X-Search-Query)
- Include search queries and X data context in metadata

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**Grok-Specific Notes**:

- Think Mode available for free (uses "quasarflux" reasoning)
- Shows step-by-step thinking process
- DeepSearch provides multi-source search with citations
- Real-time X/Twitter data integration unique to Grok
- Access to recent posts, trending topics, user mentions
- Think Mode can be toggled per conversation

---

### M-Grok-Export-Branches: Message Edit Branches

**Applicable**: ✅ Yes (message editing supported)

**Requirements**:

- Track message edit history
- Implement email threading model (Message-ID, In-Reply-To, References)
- Store each message version as separate .eml file
- Create index.json with conversation tree structure
- Support multi-level branching

**References**: Phase 8 (M-Export-Branches-0 through M-Export-Branches-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Grok-Export-Projects: Projects/Workspaces Support

**Applicable**: ✅ Yes (Grok Workspaces for Business/Enterprise)

**Goal**: Export project/workspace metadata for conversations organized within Grok Workspaces.

**Requirements**:

- Detect if conversation is part of a Grok Workspace
- Extract workspace metadata (workspace ID, name, description)
- Export workspace information in Maildir X-headers
- Handle workspace-specific context and file integrations

**TypeScript Interface**:

```typescript
interface GrokProjectInfo {
  projectId: string;
  projectName: string;
  projectDescription?: string;
  workspaceType?: 'personal' | 'business' | 'enterprise';
  cloudFileIntegrations?: string[]; // Google Drive, etc.
  collectionsEnabled?: boolean; // RAG Collections API
  createdAt?: string;
  movedToProjectAt?: string; // Timestamp when chat was moved
}
```

**Export Format**:

Maildir X-headers:

```
X-Project-ID: workspace_abc123
X-Project-Name: AI Research Team
X-Project-Description: Collaborative workspace for AI research discussions
X-Grok-Workspace-Type: business
X-Grok-Collections-Enabled: true
X-Moved-To-Project-At: 2026-01-15T14:30:00Z
```

**UI Indicators to Test**:

- Workspace name in header or sidebar
- Workspace settings/configuration access
- Cloud file integration indicators (Google Drive icons, etc.)
- Collections API usage indicators
- Workspace member list (for shared workspaces)

**Test Cases**:

```bash
# Test workspace detection
# Verify export includes workspace ID and name in X-headers

# Test workspace context preservation
# Verify workspace custom instructions and file integrations are captured

# Test Collections API integration
# Verify RAG workflow data is exported if collections are used
```

**References**:

- [Grok Workspace Launch (Dec 30, 2025)](https://x.ai/blog/grok-workspace)
- [AI-Chat-Services-Feature-Matrix.md](./AI-Chat-Services-Feature-Matrix.md) - Section 11
- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**Grok-Specific Notes**:

- Grok Workspaces launched Dec 30, 2025 for Business/Enterprise tiers
- Supports Collections API for RAG workflows
- Cloud file integration (Google Drive, etc.)
- Workspace-level collaboration features
- Not available for free tier users
- Workspace context affects conversation behavior
- Moving chat to workspace may inherit workspace instructions/files

**Acceptance Criteria**:

- [ ] Workspace ID and name extracted from UI
- [ ] Workspace type detected (personal/business/enterprise)
- [ ] Cloud file integrations identified
- [ ] Collections API usage tracked
- [ ] Workspace metadata exported in Maildir X-headers
- [ ] Chat-to-workspace association preserved
- [ ] Workspace custom instructions captured

---

## References

- [ChatServiceAdapter.design.md](./ChatServiceAdapter.design.md) - Shared interface design
- [Active work](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) - LEGACY-M10
- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) - Advanced export features
- [xAI Grok](https://x.ai/grok) - Official Grok page
- [Grok Model Card](https://data.x.ai/) - Model documentation

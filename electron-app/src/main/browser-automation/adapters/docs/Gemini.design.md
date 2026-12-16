# Gemini Adapter Design Document

## Historical scope

> Design snapshot at `61cf092f1f`. The [migration inventory](../../../../../../docs/archive/milestone-status/adapters.md#gemini) links to the active plan.
> Treat the code, UI observations and acceptance checklists below as historical evidence.

## Service Overview

| Property       | Value                               |
| -------------- | ----------------------------------- |
| Service ID     | `gemini`                            |
| Display Name   | Google Gemini                       |
| Primary URL    | `https://gemini.google.com`         |
| Authentication | Google Account                      |
| Guest Access   | Limited (sign-in prompt in sidebar) |

## Live UI state (observed 2026-12-02)

Probed with profile `profile-1` (personal account A, "Google membership") through
`ah browser run-script`.

| Element        | 2026-12-02 DOM                                                                                                                                                               |
| -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Mode picker    | `[data-test-id="bard-mode-menu-button"]` ("Open mode picker, currently Carbon")                                                                                              |
| Picker rows    | `gem-menu-item[role=menuitemradio][data-mode-id]`: "Auto — Adapts to your needs", "Everyday help — 4 Hydrogen", "Deeper analysis — 4 Neon", "Code & complex work — 4 Carbon" |
| Thinking level | `gem-menu-item[value="thinking_level"][aria-haspopup]` › submenu `menuitemradio` Low ("Fast and efficient") · Medium ("Balanced depth") · High ("Extra thorough")            |
| Deep Think     | **not offered** (no row anywhere in the picker)                                                                                                                              |
| Deep research  | `button[aria-label="Upload & tools"]` › `menuitem` "More tools" › `menuitemcheckbox` "Deep research" (beside Canvas, Guided learning)                                        |

**Deep Think.** Sources, with dates: Gemini release notes 2026-02-12 (Deep Think for
Google AI Ultra, chosen from the prompt bar); 9to5Google 2026-10-03 (coming to AI Pro;
Low/Medium/High effort levels arriving in October); 9to5Google 2026-10-22 (Ultra users told
Argon will "replace Deep Think soon"); 9to5Google 2026-11-18 and blog.google 2026-11-18
(the Gemini 4 picker above; Neon replaces Argon; 3.1 Pro leaves the picker). No source
says "Deep Think removed" explicitly; its absence from the picker is observed. `--deep-think`
now selects **Deeper analysis (4 Neon) + Thinking level High** ("Code & complex work" when
Deeper analysis is absent) and reports a `superseded` notice. A picker that still shows a
"Deep Think" row (the 2026-07..11 flat menu) is still used directly. Other levels:
`instant` → Low, `think` → Medium, `xthink` → High.

**Deep research.** The "Tools" button the adapter looked for is gone; it is now reached
through "Upload & tools" › "More tools". After the submit Gemini proposes a research plan and
waits for "Start research", which the adapter now presses (observed live on 2026-12-03; see
"Deep research" below).

**Live checks (2026-12-02, development build, `ah ask --incognito` from the checkout).**
`--instant` (no picker interaction): "PONG" in 9.3 s. **Open:** after the picker is used
(`--think`, `--xthink`, `--deep-think`), the prompt is accepted into the transcript but no
reply turn ever opens (repeatable between 14:00 and 14:31; the picker label confirmed the
selection, e.g. "currently Neon Medium"). It does not depend on the model switch, a stray
Escape, or reloading the page after the selection (the thinking level is **not** kept across
a reload: the label falls back to "currently Neon"). The same selection made through DOM clicks
on a probe page, then sent, was answered ("PONG" with Neon + High). A probe page open on the
same profile at the same time also broke Gemini (it was signed out), so concurrent use of one
profile must be avoided while investigating. The adapter now fails such a request after
120 s ("accepted the prompt but opened no reply turn") instead of waiting out the timeout, and
never returns an empty answer silently. Deep research was not run live.

**Deep research (observed 2026-12-02/03, a run of about ten minutes).** Selecting it adds a
"Deselect Deep research" chip to the composer. After the submit: (1) a `<model-response>` with
"I've put together a research plan …" and a `deep-research-confirmation-widget` holding the
plan and a "Start research" button, which must be pressed; (2) a second turn, "While I'm
researching … It might take up to 60 minutes …", whose status card moves through "Starting
research…", "Researching", "Creating your report", "Creating visual…", "Writing your report",
with a "Stop response" button; (3) "I've completed your research …", the stop button gone, and
the report in `deep-research-immersive-panel` (title `h2.title-text`, body
`message-content#extended-response-message-content`; `deep-research-source-lists` and
`thinking-panel` beside it are not the report). The plan's "Start research" button stays on the
page after the run. Gemini also keeps an unsent composer draft across sessions; the adapter now
empties the composer before typing. Reader: `gemini/deep-research-dom.ts`.

**Live checks (2026-12-03).** Driven by hand on a probe page (`ah browser run-script`) at
22:38 UTC, the flow above produced a 7,678-character report in about ten minutes. Through `ah ask
--deep-research` from the checkout, four later runs (23:23 to 00:31 UTC) were selected, planned
and started correctly, but none produced a report: three stayed "running" on Google's side (the
stop button and "may take up to 60 minutes" were still shown when the conversations were opened
in a fresh page 1.5 to 2 hours later), and one was answered "I'm sorry, I'm experiencing
unusually high traffic right now and am at full capacity. Please try again later." The stall is
therefore the service's, not the page's: it occurred with and without the Page Visibility spoof,
and survived reloads. The adapter now waits up to `--timeout` (reloading a page that shows no
change for 5 minutes), reports the capacity reply as a typed `CapabilityUnavailable`, and returns
only the report from `deep-research-immersive-panel` (fixture-tested from the probe run). An
end-to-end `ah ask` report is still to be observed. An earlier attempt failed at selection when
Playwright clicks stalled on the CDK menus; the adapter now uses the elements' own click
handlers and, on the current UI, never falls back to the legacy "Tools" strategies (which
matched "Upload & tools" and could click an unrelated "Deep research" text).

## Supported Features

| Feature                | Supported | Tier Required  | Notes                            |
| ---------------------- | --------- | -------------- | -------------------------------- |
| `ExtendedThinking`     | Yes       | Advanced/Ultra | Deep Think mode                  |
| `DeepResearch`         | Yes       | Advanced       | Multi-step research with plan    |
| `AgentMode`            | No        | -              | Not a native feature             |
| `WebSearch`            | Yes       | Free           | Integrated search                |
| `CodeExecution`        | Yes       | Free           | Code execution sandbox           |
| `ImageGeneration`      | Yes       | Free           | Imagen integration               |
| `FileUpload`           | Yes       | Free           | Images, documents                |
| `VoiceInput`           | Yes       | Free           | Microphone button                |
| `Artifacts`            | No        | -              | Not supported                    |
| `Canvas`               | Yes       | Advanced       | Collaborative canvas             |
| `ModelSelection`       | Yes       | Free           | Via "Mode picker" (Fast/Quality) |
| `ChatHistory`          | Yes       | Free           | Requires sign-in                 |
| `ChatExport`           | No        | -              | Not directly supported           |
| `ChatSharing`          | Yes       | Free           | Share conversation               |
| `ExternalIntegrations` | Yes       | Advanced       | Google Workspace                 |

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

### Quality Modes

- **Fast**: Quick responses, lower quality
- **Quality**: Balanced
- **Creative**: More elaborate responses

## Selectors

### Core Selectors

```typescript
import { selector, Selector } from '../selector';

export const geminiSelectors = {
  input: selector('div[role="textbox"][aria-label="Enter a prompt here"]')
    .withFallback('[contenteditable="true"]')
    .withDescription('Main prompt input'),

  submit: selector('button[aria-label="Send message"]')
    .withFallback('button:has-text("send")')
    .withDescription('Send message button'),

  stop: selector('button[aria-label="Stop"]').withDescription('Stop generation button'),

  responseContainer: selector('[data-message-role="model"]')
    .withFallback('.model-response')
    .withDescription('Model response container'),

  userMessage: selector('[data-message-role="user"]').withDescription('User message'),

  assistantMessage: selector('[data-message-role="model"]').withDescription('Model message'),
};
```

### Authentication Selectors

```typescript
export const geminiAuthSelectors = {
  // Logged-in detection
  loggedIn: [
    'img[alt*="Google Account"]',
    '[data-ogsr-up]', // Google account indicator
  ],

  // Logged-out detection
  loggedOut: ['a[href*="ServiceLogin"]', 'button:has-text("Sign in")'],
};
```

### Feature Selectors

```typescript
export const geminiFeatureSelectors = {
  // Mode picker
  modePicker: 'group[aria-label="Open mode picker"]',
  modeButton: 'button:has-text("Fast"), button:has-text("Quality")',

  // Deep Research
  deepResearchToggle: 'button[aria-label="Deep Research"]',
  researchPlanContainer: '[data-testid="research-plan"]',
  researchStep: '[data-testid="research-step"]',
  thinkingPanel: '[data-testid="thinking-panel"]',

  // Gems
  gemsButton: 'button[aria-label="Gems"]',
  gemList: '[data-testid="gem-list"]',

  // Upload
  uploadButton: 'button[aria-label="Open upload file menu"]',
  microphoneButton: 'button[aria-label="Microphone"]',
};
```

## URL Patterns

| Pattern                                  | Description           |
| ---------------------------------------- | --------------------- |
| `https://gemini.google.com/app`          | Main app / New chat   |
| `https://gemini.google.com/app/{id}`     | Existing conversation |
| `https://gemini.google.com/app/download` | Download page         |

## Implementation

### GeminiAdapter Class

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
import { geminiSelectors, geminiAuthSelectors, geminiFeatureSelectors } from './selectors';
import { ChatError } from '../errors';

export class GeminiAdapter extends ChatServiceAdapter {
  readonly serviceId = 'gemini';
  readonly displayName = 'Google Gemini';
  readonly primaryUrl = 'https://gemini.google.com/app';

  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.WebSearch,
    ChatFeature.CodeExecution,
    ChatFeature.ImageGeneration,
    ChatFeature.FileUpload,
    ChatFeature.VoiceInput,
    ChatFeature.ModelSelection,
    ChatFeature.ChatHistory,
    ChatFeature.ChatSharing,
    // Advanced features - detected dynamically
    // ChatFeature.ExtendedThinking,
    // ChatFeature.DeepResearch,
    // ChatFeature.Canvas,
    // ChatFeature.ExternalIntegrations,
  ]);

  supports(feature: ChatFeature): boolean {
    return GeminiAdapter.SUPPORTED_FEATURES.has(feature);
  }

  supportedFeatures(): Set<ChatFeature> {
    return new Set(GeminiAdapter.SUPPORTED_FEATURES);
  }

  availableModels() {
    return [
      {
        id: 'fast',
        displayName: 'Fast',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'quality',
        displayName: 'Quality',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'creative',
        displayName: 'Creative',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
    ];
  }

  // === Selectors ===
  inputSelector() {
    return geminiSelectors.input;
  }
  submitSelector() {
    return geminiSelectors.submit;
  }
  stopSelector() {
    return geminiSelectors.stop;
  }
  responseContainerSelector() {
    return geminiSelectors.responseContainer;
  }
  messageSelector(role: MessageRole) {
    switch (role) {
      case MessageRole.User:
        return geminiSelectors.userMessage;
      case MessageRole.Assistant:
        return geminiSelectors.assistantMessage;
      case MessageRole.System:
        return selector('[data-message-role="system"]');
    }
  }
  streamingIndicatorSelector() {
    return geminiSelectors.stop;
  }
  sidebarSelector() {
    return selector('[data-testid="conversation-list"]');
  }
  chatItemSelector() {
    return selector('[data-testid="conversation-item"]');
  }
  newChatSelector() {
    return selector('[data-testid="new-chat-button"]');
  }

  // === Implementation - see milestones below ===
}
```

## Implementation Milestones

### M-Gemini-0: Login Verification

**Goal**: Verify that the browser profile is authenticated to Gemini.

**Dependencies**: M0.L (Manual Login Setup)

**Test**: `gemini-adapter.spec.ts::test_gemini_login_verification`

```typescript
import { test, expect } from '@playwright/test';
import { GeminiAdapter } from '../src/main/browser-automation/adapters/gemini';
import { playwrightManager } from '../src/main/browser-automation/playwright-manager';

test('Gemini login verification', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const status = await adapter.verifyLogin(webview);
  // Check for Google account avatar or sign-in prompt

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Detects authenticated state
- [ ] Detects unauthenticated state
- [ ] Handles partial auth (guest mode)

---

### M-Gemini-1: Chat History Listing

**Goal**: List available chats from the sidebar.

**Dependencies**: M-Gemini-0

**Test**: `gemini-adapter.spec.ts::test_gemini_list_chats`

```typescript
test('Gemini list chats', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const chats = await adapter.listChats(webview, {});
  // Verify chat summaries

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Returns list of chats
- [ ] Extracts chat ID and title

---

### M-Gemini-2: Load Chat Messages

**Goal**: Load and enumerate messages from a specific chat.

**Dependencies**: M-Gemini-1

**Test**: `gemini-adapter.spec.ts::test_gemini_load_chat_messages`

```typescript
test('Gemini load chat messages', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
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

### M-Gemini-3: New Chat Creation

**Goal**: Create a new chat session.

**Dependencies**: M-Gemini-0

**Test**: `gemini-adapter.spec.ts::test_gemini_new_chat`

```typescript
test('Gemini new chat', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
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

### M-Gemini-4: Prompt Submission

**Goal**: Submit a prompt and wait for response.

**Dependencies**: M-Gemini-3

**Test**: `gemini-adapter.spec.ts::test_gemini_submit_prompt`

```typescript
test('Gemini submit prompt', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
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

### M-Gemini-5: Streaming Observation

**Goal**: Observe streaming response events.

**Dependencies**: M-Gemini-4

**Test**: `gemini-adapter.spec.ts::test_gemini_streaming`

```typescript
test('Gemini streaming', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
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

### M-Gemini-6: Quality Mode Selection

**Goal**: Change the quality mode.

**Dependencies**: M-Gemini-0

**Test**: `gemini-adapter.spec.ts::test_gemini_quality_mode`

```typescript
test('Gemini quality mode', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const gemini = adapter as GeminiService;
  await gemini.setQualityMode(webview, 'quality');

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Opens mode picker
- [ ] Selects quality mode, and resolves only once the picker shows that row checked

---

### M-Gemini-7: Deep Research (Advanced)

**Goal**: Use Deep Research for comprehensive queries.

**Dependencies**: M-Gemini-5, Advanced subscription

**Test**: `gemini-adapter.spec.ts::test_gemini_deep_research`

```typescript
test.skip('Gemini deep research (requires Advanced)', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  if (!adapter.supports(ChatFeature.DeepResearch)) {
    return;
  }

  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.startDeepResearch(
    webview,
    'Latest developments in quantum computing 2025',
    {},
  )) {
    events.push(event);
  }

  // Should see research plan and source events
  const hasPlan = events.some(e => e.event === 'research_plan_created');
  const hasSources = events.some(e => e.event === 'research_source');
  expect(hasPlan || hasSources).toBe(true);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Activates research mode
- [ ] Yields research plan events
- [ ] Yields source events

---

### M-Gemini-8: Gems

**Goal**: List and select Gems.

**Dependencies**: M-Gemini-0

**Test**: `gemini-adapter.spec.ts::test_gemini_gems`

```typescript
test('Gemini gems', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const gemini = adapter as GeminiService;

  // The test account holds a Gem named `ah-test-gem`
  const gems = await gemini.listGems(webview);
  const gem = gems.find(g => g.name === 'ah-test-gem');
  expect(gem, "the test account's Gem is listed").toBeDefined();

  await gemini.selectGem(webview, gem!.id);
  await expect(webview.getByText(gem!.name)).toBeVisible();

  await expect(gemini.selectGem(webview, 'no-such-gem')).rejects.toMatchObject({
    code: 'ElementNotFound',
  });

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Lists the account's Gems
- [ ] Selects a listed Gem, and refuses an unknown one with `ElementNotFound`

---

### M-Gemini-9: Google Workspace Integration (Advanced)

**Goal**: Connect Google Workspace services.

**Dependencies**: M-Gemini-0, Advanced subscription

**Test**: `gemini-adapter.spec.ts::test_gemini_workspace_integration`

```typescript
test.skip('Gemini workspace integration (requires Advanced)', async () => {
  const adapter = new GeminiAdapter(playwrightManager);
  const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

  const gemini = adapter as GeminiService;
  await gemini.connectWorkspace(webview, ['gmail', 'drive']);

  await playwrightManager.shutdown();
});
```

**Acceptance Criteria**:

- [ ] Opens workspace settings
- [ ] Connects services, and resolves only once the settings show each one connected

## Gemini-Specific Service Interface

Each operation does what
[Gemini-Adapter.md § Gemini-Specific Interface](../../../../../../crates/cloud-providers/docs/Gemini-Adapter.md#gemini-specific-interface)
specifies for its Rust counterpart, and fails with the `ChatError` code of the
same name: no operation resolves without having acted, and an empty list means
the page shows none.

```typescript
export type GeminiMode = 'fast' | 'quality' | 'creative';
export type GoogleService = 'gmail' | 'drive' | 'calendar' | 'docs';

export interface GemInfo {
  id: string;
  name: string;
  description?: string;
}

export interface GeminiResearchOptions {
  maxDurationMs?: number;
  maxSources?: number;
  background?: boolean;
}

export interface GeminiService extends ChatServiceAdapter {
  /** Start Deep Research with custom options */
  startDeepResearchExtended(
    frame: Frame,
    query: string,
    options?: GeminiResearchOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown>;

  /** List available Gems (custom personas) */
  listGems(frame: Frame): Promise<GemInfo[]>;

  /** Select a Gem */
  selectGem(frame: Frame, gemId: string): Promise<void>;

  /** Connect Google Workspace */
  connectWorkspace(frame: Frame, services: GoogleService[]): Promise<void>;

  /** Set quality mode (Fast, Quality, etc.) */
  setQualityMode(frame: Frame, mode: GeminiMode): Promise<void>;
}
```

## Milestone Dependency Graph

```
M-Gemini-0 (Login Verification)
    |
    +---> M-Gemini-1 (Chat History)
    |        |
    |        +---> M-Gemini-2 (Load Messages)
    |
    +---> M-Gemini-3 (New Chat)
    |        |
    |        +---> M-Gemini-4 (Prompt Submission)
    |                 |
    |                 +---> M-Gemini-5 (Streaming)
    |                          |
    |                          +---> M-Gemini-7 (Deep Research)
    |
    +---> M-Gemini-6 (Quality Mode)
    |
    +---> M-Gemini-8 (Gems)
    |
    +---> M-Gemini-9 (Workspace Integration)
```

## Maildir Export Advanced Features

The following advanced features extend the Maildir-based chat export system. See [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) for detailed specifications.

### M-Gemini-Export-Incr: Incremental Updates

**Applicable**: ✅ Yes

**Requirements**:

- Track `messageCount` and `lastSyncedAt` in Maildir metadata
- Detect new messages in existing conversations
- Detect new conversation threads
- Support `--incremental` flag in chat-sync.ts

**References**: Phase 4 (M-Export-Incr-0 through M-Export-Incr-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Gemini-Export-Files: File Attachments

**Applicable**: ✅ Yes (FileUpload feature supported)

**Requirements**:

- Download images, PDFs, documents from conversation messages
- Store in `attachments/{chatid}/` subdirectory
- Include attachment metadata (filename, path, type, size, URL) in JSON
- Handle inline images and document references

**References**: Phase 5 (M-Export-Files-0 through M-Export-Files-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Gemini-Export-Canvas: Canvas Documents

**Applicable**: ✅ Yes (Canvas feature for Advanced tier)

**Requirements**:

- Detect Canvas documents in conversation responses
- Extract Canvas content and metadata
- Store in `canvas/{chatid}/` subdirectory with version history
- Link Canvas documents to messages in JSON metadata

**References**: Phase 6 (M-Export-Canvas-0 through M-Export-Canvas-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**Gemini-Specific Notes**:

- Canvas available for Advanced tier users
- Supports collaborative editing similar to ChatGPT Canvas

---

### M-Gemini-Export-Thoughts: Deep Think & Research Sources

**Applicable**: ✅ Yes (ExtendedThinking and DeepResearch features)

**Requirements**:

- Extract Deep Think reasoning content
- Extract Deep Research plan and progress
- Extract source citations from searches
- Map to email headers (X-Reasoning, X-Sources, X-Research-Plan)
- Include search queries and research steps in metadata

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**Gemini-Specific Notes**:

- Deep Think mode available for Advanced/Ultra tiers
- Deep Research creates multi-step research plans
- Shows thinking panel with progress
- Streams questions and answers iteratively
- Provides extensive source citations
- Can run in background mode

---

### M-Gemini-Export-Branches: Message Edit Branches

**Applicable**: ✅ Yes (message editing supported)

**Requirements**:

- Track message edit history
- Implement email threading model (Message-ID, In-Reply-To, References)
- Store each message version as separate .eml file
- Create index.json with conversation tree structure
- Support multi-level branching

**References**: Phase 8 (M-Export-Branches-0 through M-Export-Branches-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Gemini-Export-Extensions: Google Workspace Extensions Tracking

**Applicable**: ✅ Yes (Google Workspace Extensions)

**Requirements**:

- Detect which Workspace services were activated per conversation
- Track explicit mentions that triggered extension activation
- Capture data/references pulled from Workspace services
- Extract extension usage metadata
- Store extension activation in X-headers

**Extension Activation Detection**:

**Per-conversation requirement** (Critical):

- User must explicitly mention service in **each new chat**
- Keywords: "Gmail", "email", "Docs", "documents", "Drive", "PDFs", "events", "Calendar", "to-dos", "Tasks", "notes", "Keep"
- Follow-up messages in same chat don't need re-mention
- First message analysis is critical

**Available Extensions**:

- Gmail (email search and reference)
- Google Drive (file search and access)
- Google Docs (document search)
- Calendar (event lookup)
- Tasks (to-do list access)
- Keep (notes search)

**Extension Usage Extraction**:

```typescript
interface WorkspaceExtensionUsage {
  service: 'Gmail' | 'Drive' | 'Docs' | 'Calendar' | 'Tasks' | 'Keep';
  activatedAt: string; // ISO timestamp of first mention
  activationKeyword: string; // "email", "calendar", etc.
  dataRetrieved?: {
    type: string; // "email", "file", "event", etc.
    count: number;
    references: string[]; // IDs or titles of items referenced
  };
}
```

**Export Format**:

Maildir X-headers:

```
X-Gemini-Extensions: Gmail,Calendar,Drive
X-Gemini-Extension-Activation: Gmail(email@msg1),Calendar(events@msg1),Drive(PDFs@msg3)
```

Extension usage stored as structured data in message metadata.

**UI Indicators**:

- Look for Workspace service mentions in first user message
- Citations/references to emails, files, events in responses
- "Found in Gmail", "From your Google Drive" indicators
- File/email previews embedded in responses

**Requirements**:

- Gemini conversation history must be enabled
- Smart features in Gmail must be ON
- Admin setting "Allow access to Workspace apps" must be enabled (ON by default)

**Test Cases**:

```bash
# Test explicit activation:
# Start new chat with "Show me emails about project X"
# Verify export captures Gmail extension activated via "emails" keyword

# Test follow-up behavior:
# Continue conversation: "What about calendar events?"
# Verify export captures Calendar extension activated via "calendar events"

# Test data retrieval:
# Ask "Find PDFs in my Drive"
# Verify export captures Drive extension + file references returned
```

**References**:

- [Connect Google Workspace to Gemini](https://support.google.com/gemini/answer/15229592)
- [Turn Google apps in Gemini on or off (Admin)](https://support.google.com/a/answer/15293691)
- [Google Workspace Extensions Beta Announcement](https://workspaceupdates.googleblog.com/2024/07/gemini-workspace-extensions-beta.html)
- [Google Workspace Apps GA Announcement](https://workspaceupdates.googleblog.com/2025/05/google-workspace-apps-are-now-generally-available-for-the-gemini-app.html)

**Gemini-Specific Notes**:

- **Per-chat activation required**: Must explicitly mention service in each new chat (critical difference from ChatGPT)
- Follow-ups in same conversation don't need re-mention
- Admin can control access at organization level
- GA rollout completed May 2025
- Extensions available across Gemini tiers (admin-controlled)
- Integration requires conversation history enabled
- Smart features must be ON in Gmail settings

---

### M-Gemini-Export-Projects: Projects Support

**Applicable**: ⚠️ In Development (UI designed but not released as of Jan 2026)

**Status**: Gemini Projects feature is currently in development. The UI has been designed but the feature has not been released to users yet. It may launch for Enterprise users first.

**References**:

- [AI-Chat-Services-Feature-Matrix.md](./AI-Chat-Services-Feature-Matrix.md) - Section 11
- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**Note**: Implementation of this milestone should be deferred until Gemini Projects becomes generally available. Only third-party Chrome extensions currently provide project-like organization for Gemini chats.

---

## References

- [ChatServiceAdapter.design.md](./ChatServiceAdapter.design.md) - Shared interface design
- [Active work](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) - LEGACY-M10
- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) - Advanced export features
- [Gemini Deep Research](https://ai.google.dev/gemini-api/docs/deep-research) - Deep Research API docs

# Extending Chat Service Adapters

This guide explains how to create new chat service adapters for the ask-expert system. Chat service adapters enable browser automation of AI chat services (like ChatGPT, Claude, Gemini, and Grok) through Playwright.

## Overview

The chat service adapter system provides a unified interface for automating web-based AI chat services. Each adapter implements browser automation for a specific service, handling:

- Authentication verification
- Prompt submission and response streaming
- Chat history management
- Service-specific features (model selection, web search, etc.)

## Architecture

The adapter system consists of several key components:

```
electron-app/src/main/browser-automation/adapters/
  index.ts           # Main entry point, re-exports all adapters
  types.ts           # Shared data types (ChatStreamEvent, ChatFeature, etc.)
  errors.ts          # Structured error handling (ChatError class)
  selector.ts        # DOM selector utilities with fallback support
  base-adapter.ts    # Abstract base class (ChatServiceAdapter)
  claude/            # Claude.ai adapter
    index.ts         # ClaudeAdapter implementation
    selectors.ts     # Claude-specific DOM selectors
  chatgpt/           # ChatGPT adapter
    index.ts         # ChatGptAdapter implementation
    selectors.ts     # ChatGPT-specific DOM selectors
  gemini/            # Gemini adapter
  grok/              # Grok adapter
```

## Creating a New Adapter

### Step 1: Create the Directory Structure

Create a new directory for your adapter under `electron-app/src/main/browser-automation/adapters/`:

```bash
mkdir -p electron-app/src/main/browser-automation/adapters/myservice
touch electron-app/src/main/browser-automation/adapters/myservice/index.ts
touch electron-app/src/main/browser-automation/adapters/myservice/selectors.ts
```

### Step 2: Define Service-Specific Selectors

Create a `selectors.ts` file with DOM selectors for your service. Use the `selector()` utility for fallback support:

```typescript
// myservice/selectors.ts
import { selector } from '../selector.js';

/**
 * Core selectors for MyService chat interface.
 */
export const myServiceSelectors = {
  /**
   * Main prompt input.
   * Document the input type (textarea, contenteditable, etc.).
   */
  input: selector('[data-testid="prompt-input"]')
    .withFallback('textarea.chat-input')
    .withFallback('[contenteditable="true"]')
    .withDescription('Main prompt input'),

  /**
   * Send message button.
   */
  submit: selector('[data-testid="send-button"]')
    .withFallback('button[aria-label="Send"]')
    .withFallback('button:has-text("Send")')
    .withDescription('Send message button'),

  /**
   * Stop generation button (visible during streaming).
   */
  stop: selector('[data-testid="stop-button"]')
    .withFallback('button[aria-label="Stop"]')
    .withDescription('Stop generation button'),

  /**
   * Assistant message container.
   */
  responseContainer: selector('[data-message-role="assistant"]')
    .withFallback('.assistant-message')
    .withDescription('Assistant message container'),

  /**
   * User message element.
   */
  userMessage: selector('[data-message-role="user"]').withDescription('User message'),

  /**
   * Assistant message element.
   */
  assistantMessage: selector('[data-message-role="assistant"]').withDescription(
    'Assistant message',
  ),

  /**
   * System message element (if supported).
   */
  systemMessage: selector('[data-message-role="system"]').withDescription('System message'),

  /**
   * Streaming indicator (stop button visibility or dedicated element).
   */
  streamingIndicator: selector('[data-testid="stop-button"]')
    .withFallback('[data-streaming="true"]')
    .withDescription('Streaming indicator'),
};

/**
 * Authentication-related selectors.
 */
export const myServiceAuthSelectors = {
  /** Selectors indicating logged-in state */
  loggedIn: ['[data-testid="user-menu"]', '.user-avatar', '[data-testid="profile-button"]'],

  /** Selectors indicating logged-out state */
  loggedOut: [
    'button:has-text("Log in")',
    'button:has-text("Sign up")',
    '[data-testid="login-button"]',
  ],
};

/**
 * Chat history sidebar selectors.
 */
export const myServiceHistorySelectors = {
  sidebar: selector('[data-testid="conversation-list"]')
    .withFallback('.sidebar')
    .withDescription('Conversation history sidebar'),

  chatItem: selector('[data-testid="conversation-item"]')
    .withFallback('a[href^="/chat/"]')
    .withDescription('Individual chat item'),

  newChat: selector('[data-testid="new-chat-button"]')
    .withFallback('button:has-text("New chat")')
    .withDescription('New chat button'),
};
```

### Step 3: Implement the Adapter Class

Create an `index.ts` file that extends `ChatServiceAdapter`:

```typescript
// myservice/index.ts
import type { Frame } from 'playwright';
import { ChatServiceAdapter, MessageRole, ChatSession } from '../base-adapter.js';
import type { Selector, SelectorBuilder } from '../selector.js';
import {
  ChatFeature,
  type ModelInfo,
  type ChatMessage,
  type ChatStreamEvent,
  type SubmitOptions,
  type ListChatsOptions,
  type ChatSummary,
  type LoginStatus,
} from '../types.js';
import {
  myServiceSelectors,
  myServiceAuthSelectors,
  myServiceHistorySelectors,
} from './selectors.js';
import { ChatError } from '../errors.js';

/**
 * MyService adapter for browser automation.
 */
export class MyServiceAdapter extends ChatServiceAdapter {
  /** Unique service identifier */
  readonly serviceId = 'myservice';

  /** Human-readable service name */
  readonly displayName = 'MyService';

  /** Primary URL for the service */
  readonly primaryUrl = 'https://myservice.example.com';

  /**
   * Features supported by this service.
   */
  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.WebSearch,
    ChatFeature.ChatHistory,
    // Add features your service supports
  ]);

  // ============================================================================
  // ChatCapabilities implementation
  // ============================================================================

  supports(feature: ChatFeature): boolean {
    return MyServiceAdapter.SUPPORTED_FEATURES.has(feature);
  }

  supportedFeatures(): Set<ChatFeature> {
    return new Set(MyServiceAdapter.SUPPORTED_FEATURES);
  }

  availableModels(): ModelInfo[] {
    return [
      {
        id: 'model-v1',
        displayName: 'MyService Model v1',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      // Add more models as needed
    ];
  }

  // ============================================================================
  // Selector implementations (required abstract methods)
  // ============================================================================

  inputSelector(): Selector {
    return myServiceSelectors.input;
  }

  submitSelector(): Selector {
    return myServiceSelectors.submit;
  }

  stopSelector(): Selector | null {
    return myServiceSelectors.stop;
  }

  responseContainerSelector(): Selector {
    return myServiceSelectors.responseContainer;
  }

  messageSelector(role: MessageRole): Selector {
    switch (role) {
      case MessageRole.User:
        return myServiceSelectors.userMessage;
      case MessageRole.Assistant:
        return myServiceSelectors.assistantMessage;
      case MessageRole.System:
        return myServiceSelectors.systemMessage;
    }
  }

  streamingIndicatorSelector(): Selector | null {
    return myServiceSelectors.streamingIndicator;
  }

  sidebarSelector(): Selector {
    return myServiceHistorySelectors.sidebar;
  }

  chatItemSelector(): Selector {
    return myServiceHistorySelectors.chatItem;
  }

  newChatSelector(): Selector {
    return myServiceHistorySelectors.newChat;
  }

  // ============================================================================
  // Authentication
  // ============================================================================

  async verifyLogin(frame: Frame): Promise<LoginStatus> {
    // Check for logged-in indicators
    for (const selector of myServiceAuthSelectors.loggedIn) {
      try {
        const element = await frame.$(selector);
        if (element) {
          // Report who is signed in (service-specific: the account's email or
          // handle, read from the user menu). Login acquisition compares it with
          // the profile's expected account and refuses any other account
          const username = await this.readAccountIdentifier(frame);
          return { status: 'authenticated', username };
        }
      } catch {
        continue;
      }
    }

    // Check for logged-out indicators
    for (const selector of myServiceAuthSelectors.loggedOut) {
      try {
        const element = await frame.$(selector);
        if (element) {
          return { status: 'not_authenticated' };
        }
      } catch {
        continue;
      }
    }

    return { status: 'unknown' };
  }

  // ============================================================================
  // Chat Interface (Core Methods)
  // ============================================================================

  /**
   * Submit a prompt and receive streaming events.
   *
   * This is the most important method - it handles the full interaction cycle:
   * 1. Observe DOM mutations, installed before anything is sent
   * 2. Type the prompt and click send
   * 3. Wait for positive evidence that the answer to this prompt has begun
   * 4. Yield events until the streaming indicator is gone
   *
   * `completed` is yielded only after the answer was seen to start and then to
   * finish. A deadline that passes throws `ChatError.timeout`; it is never
   * reported as `completed`.
   */
  async *submitPrompt(
    frame: Frame,
    prompt: string,
    options?: SubmitOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    const startTime = Date.now();
    const timeout = options?.timeout ?? 120000;
    const startTimeout = Math.min(timeout, 30000);
    const observerId = `myservice_${Date.now()}_${Math.random().toString(36).substring(2, 9)}`;
    const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
    const assistantCount = async () =>
      (await this.enumerateMessages(frame)).filter(m => m.role === MessageRole.Assistant).length;

    // Step 1: Observe before sending, so the first chunk cannot be missed
    await this.setupStreamingObserver(frame, observerId);
    try {
      const answersBefore = await assistantCount();

      // Step 2: Type the prompt and click send
      await this.typeIntoInput(frame, prompt);
      await this.clickSubmit(frame);
      yield {
        event: 'started',
        timestamp: new Date(),
      };

      // Step 3: Wait until this prompt's answer has begun: a new assistant
      // message, or a visible streaming indicator
      while (!(await this.isStreaming(frame)) && (await assistantCount()) <= answersBefore) {
        if (Date.now() - startTime >= startTimeout) {
          throw ChatError.timeout('response start', startTimeout);
        }
        await sleep(50);
      }

      // Step 4: Poll and yield events until streaming stops. Each observed
      // value is a snapshot of the whole answer, so only the part that
      // extends what was already shown is a delta; a snapshot that rewrites
      // earlier text is kept, and `completed` carries the final one.
      let lastContent = '';
      let shown = '';
      for (;;) {
        const isCurrentlyStreaming = await this.isStreaming(frame);
        const snapshots = await this.pollStreamingObserver(frame, observerId);

        for (const snapshot of snapshots) {
          if (snapshot.answerIndex < answersBefore) continue; // an earlier answer
          lastContent = snapshot.text;
          if (lastContent.startsWith(shown) && lastContent.length > shown.length) {
            yield { event: 'text_delta', content: lastContent.substring(shown.length) };
            shown = lastContent;
          }
        }

        if (!isCurrentlyStreaming) break;
        if (Date.now() - startTime >= timeout) {
          throw ChatError.timeout('streaming completion', timeout);
        }
        await sleep(50);
      }

      // Step 5: The answer started and finished; `content` is authoritative
      yield {
        event: 'completed',
        durationMs: Date.now() - startTime,
        content: lastContent,
      };
    } finally {
      // Runs on success, on a thrown timeout, and when the caller stops iterating
      await this.cleanupStreamingObserver(frame, observerId);
    }
  }

  async isStreaming(frame: Frame): Promise<boolean> {
    const stopSelectorObj = this.stopSelector();
    if (!stopSelectorObj) return false;

    const builder = stopSelectorObj as SelectorBuilder;
    const stopButton = await builder.findOn(frame);
    if (!stopButton) return false;

    return await stopButton.isVisible();
  }

  async stopGeneration(frame: Frame): Promise<void> {
    const stopSelectorObj = this.stopSelector();
    if (!stopSelectorObj) return;

    const builder = stopSelectorObj as SelectorBuilder;
    const stopButton = await builder.findOn(frame);
    if (stopButton && (await stopButton.isVisible())) {
      await stopButton.click();
    }
  }

  async enumerateMessages(frame: Frame): Promise<ChatMessage[]> {
    const messageElements = await frame.$$('[data-message-role]');
    const messages: ChatMessage[] = [];

    for (const element of messageElements) {
      const roleAttr = await element.getAttribute('data-message-role');
      if (!roleAttr) continue;

      let role: MessageRole;
      switch (roleAttr) {
        case 'user':
          role = MessageRole.User;
          break;
        case 'assistant':
          role = MessageRole.Assistant;
          break;
        case 'system':
          role = MessageRole.System;
          break;
        default:
          continue;
      }

      const content = (await element.textContent())?.trim() ?? '';
      const id = (await element.getAttribute('data-message-id')) ?? undefined;
      messages.push({ role, content, id });
    }

    return messages;
  }

  // ============================================================================
  // Chat History
  // ============================================================================

  async listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    const chatItemSelectorObj = this.chatItemSelector() as SelectorBuilder;
    const chatElements = await chatItemSelectorObj.findAllOn(frame);
    const chats: ChatSummary[] = [];

    for (const element of chatElements) {
      const href = await element.getAttribute('href');
      let id: string | undefined;
      if (href) {
        const match = href.match(/\/chat\/([^/?#]+)/);
        if (match) id = match[1];
      }
      if (!id) continue;

      const title = await element.textContent();
      chats.push({
        id,
        title: title?.trim() || undefined,
        url: href ?? undefined,
      });
    }

    if (options?.limit !== undefined && options.limit >= 0) {
      return chats.slice(0, options.limit);
    }
    return chats;
  }

  async loadChat(frame: Frame, chatId: string): Promise<ChatSession> {
    const chatUrl = `${this.primaryUrl}/chat/${chatId}`;
    await frame.goto(chatUrl, { waitUntil: 'domcontentloaded' });

    try {
      await frame.waitForSelector('[data-message-role]', {
        state: 'attached',
        timeout: 10000,
      });
    } catch {
      // Chat might be empty
    }

    const messages = await this.enumerateMessages(frame);
    return new ChatSession(chatId, null, this.serviceId, frame.url(), messages, this, frame);
  }

  async newChat(frame: Frame): Promise<ChatSession> {
    const newChatSelectorObj = this.newChatSelector() as SelectorBuilder;
    const newChatButton = await newChatSelectorObj.waitOn(frame, { timeout: 10000 });
    await newChatButton.click();
    await frame.page()?.waitForTimeout(500);

    const inputSelectorObj = this.inputSelector() as SelectorBuilder;
    await inputSelectorObj.waitOn(frame, { timeout: 10000 });

    const newChatId = `new-chat-${Date.now()}`;
    return new ChatSession(newChatId, null, this.serviceId, frame.url(), [], this, frame);
  }

  // ============================================================================
  // Private Helper Methods (Streaming Observer)
  // ============================================================================

  private async setupStreamingObserver(frame: Frame, observerId: string): Promise<void> {
    const containerSelector =
      '[data-testid="response-container"], .messages, [role="presentation"]';
    await frame.evaluate(
      ({ selector, id }) => {
        type ObserverStore = Record<string, unknown>;
        const win = window as unknown as { __observerStore?: ObserverStore };
        if (!win.__observerStore) win.__observerStore = {};
        const store = win.__observerStore;

        const container = document.querySelector(selector);
        if (!container) {
          store[id] = [];
          store[`${id}_stop`] = () => {};
          return;
        }

        // One snapshot per change: the whole text of the newest assistant
        // message and its position among the assistant messages. Fragments
        // (a single text node) are never recorded.
        const events: { answerIndex: number; text: string }[] = [];
        store[id] = events;

        const observer = new MutationObserver(() => {
          const answers = container.querySelectorAll('[data-message-role="assistant"]');
          const newest = answers[answers.length - 1];
          if (!newest) return;
          const text = newest.textContent || '';
          const previous = events[events.length - 1];
          if (text && (!previous || previous.text !== text)) {
            events.push({ answerIndex: answers.length - 1, text });
          }
        });

        observer.observe(container, {
          childList: true,
          subtree: true,
          characterData: true,
        });

        store[`${id}_stop`] = () => observer.disconnect();
      },
      { selector: containerSelector, id: observerId },
    );
  }

  private async pollStreamingObserver(
    frame: Frame,
    observerId: string,
  ): Promise<{ answerIndex: number; text: string }[]> {
    return await frame.evaluate(id => {
      type Snapshot = { answerIndex: number; text: string };
      type ObserverStore = Record<string, Snapshot[] | (() => void) | undefined>;
      const win = window as unknown as { __observerStore?: ObserverStore };
      const store = win.__observerStore;
      if (!store) return [];
      const arr = store[id] as Snapshot[] | undefined;
      if (!arr) return [];
      const result = [...arr];
      arr.length = 0;
      return result;
    }, observerId);
  }

  private async cleanupStreamingObserver(frame: Frame, observerId: string): Promise<void> {
    await frame.evaluate(id => {
      type ObserverStore = Record<string, string[] | (() => void) | undefined>;
      const win = window as unknown as { __observerStore?: ObserverStore };
      const store = win.__observerStore;
      if (!store) return;
      const stopFn = store[`${id}_stop`] as (() => void) | undefined;
      if (stopFn) stopFn();
      store[id] = undefined;
      store[`${id}_stop`] = undefined;
    }, observerId);
  }
}

// Re-export selectors
export {
  myServiceSelectors,
  myServiceAuthSelectors,
  myServiceHistorySelectors,
} from './selectors.js';
```

### Step 4: Register the Adapter

Add exports for your adapter in `electron-app/src/main/browser-automation/adapters/index.ts`:

```typescript
// Add to index.ts

// Re-export MyService adapter and selectors
export {
  MyServiceAdapter,
  myServiceSelectors,
  myServiceAuthSelectors,
  myServiceHistorySelectors,
} from './myservice/index.js';
```

## Event Types

Adapters emit `ChatStreamEvent` objects during streaming. Here are the main event types to emit:

### Lifecycle Events

| Event       | Description                     | Required Fields                             |
| ----------- | ------------------------------- | ------------------------------------------- |
| `started`   | Streaming has begun             | `timestamp: Date`                           |
| `completed` | Streaming finished successfully | `durationMs?: number`, `usage?: TokenUsage` |
| `failed`    | Streaming encountered an error  | `error: string`, `recoverable: boolean`     |

### Content Events

| Event               | Description                | Required Fields                          |
| ------------------- | -------------------------- | ---------------------------------------- |
| `text_delta`        | New text content chunk     | `content: string`                        |
| `thinking_delta`    | Thinking/reasoning content | `content: string`, `summarized: boolean` |
| `thinking_complete` | Thinking phase finished    | `tokenCount?: number`                    |

### Research Events (for deep research mode)

| Event                   | Description              | Required Fields                                   |
| ----------------------- | ------------------------ | ------------------------------------------------- |
| `research_plan_created` | Research plan with steps | `steps: ResearchStep[]`                           |
| `research_step_update`  | Step status changed      | `stepIndex: number`, `status: ResearchStepStatus` |
| `research_source`       | Found a research source  | `url: string`, `title?: string`                   |

### Artifact Events (for services like Claude)

| Event            | Description                  | Required Fields                                    |
| ---------------- | ---------------------------- | -------------------------------------------------- |
| `artifact_start` | Artifact generation begins   | `artifactId: string`, `artifactType: ArtifactType` |
| `artifact_delta` | Artifact content chunk       | `artifactId: string`, `content: string`            |
| `artifact_end`   | Artifact generation complete | `artifactId: string`                               |

### Code Block Events

| Event              | Description        | Required Fields     |
| ------------------ | ------------------ | ------------------- |
| `code_block_start` | Code block begins  | `language?: string` |
| `code_delta`       | Code content chunk | `content: string`   |
| `code_block_end`   | Code block ends    | (none)              |

### Other Events

| Event                    | Description               | Required Fields                      |
| ------------------------ | ------------------------- | ------------------------------------ |
| `citation`               | Source citation           | `index: number`, `url: string`       |
| `image_generation_start` | Image generation begins   | `prompt: string`, `count: number`    |
| `image_generated`        | Image generated           | `url: string`, `index: number`       |
| `tool_call_start`        | Tool/function call begins | `toolId: string`, `toolName: string` |
| `tool_call_end`          | Tool/function call ends   | `toolId: string`, `success: boolean` |

## ChatFeature Enum

Declare which features your service supports via the `supports()` method and `SUPPORTED_FEATURES` set:

```typescript
export enum ChatFeature {
  // Response modes
  ExtendedThinking = 'extended_thinking', // Reasoning/thinking mode
  DeepResearch = 'deep_research', // Multi-step web research
  AgentMode = 'agent_mode', // Autonomous task execution
  WebSearch = 'web_search', // Web search integration
  CodeExecution = 'code_execution', // Code sandbox

  // Content types
  ImageGeneration = 'image_generation', // DALL-E, etc.
  VideoGeneration = 'video_generation', // Video generation
  FileUpload = 'file_upload', // Document upload
  VoiceInput = 'voice_input', // Voice input

  // UI Features
  Artifacts = 'artifacts', // Claude artifacts
  Canvas = 'canvas', // Collaborative editing
  ModelSelection = 'model_selection', // Model picker

  // Integrations
  McpIntegration = 'mcp_integration', // MCP servers
  ExternalIntegrations = 'external_integrations',

  // History
  ChatHistory = 'chat_history', // Sidebar history
  ChatExport = 'chat_export', // Export functionality
  ChatSharing = 'chat_sharing', // Share conversations
}
```

## Error Handling

Use the `ChatError` class for structured error handling:

```typescript
import { ChatError } from '../errors.js';

// Feature not supported
throw ChatError.featureNotSupported(ChatFeature.DeepResearch);

// Element not found
throw ChatError.elementNotFound('Submit button', '[data-testid="submit"]');

// Timeout
throw ChatError.timeout('streaming completion', 120000);

// Not authenticated
throw ChatError.notAuthenticated('myservice');

// Rate limited
throw ChatError.rateLimited(60000); // retry after 60 seconds

// Service error
throw ChatError.serviceError('API returned 500', 500);
```

Error codes available:

- `FeatureNotSupported` - Feature not available
- `NotImplemented` - Method not implemented
- `NotAuthenticated` - User not logged in
- `SessionExpired` - Session has expired
- `RateLimited` - Rate limit hit
- `ElementNotFound` - DOM element missing
- `Timeout` - Operation timed out
- `NavigationFailed` - Page navigation failed
- `StreamingError` - Error during streaming
- `PageError` - JavaScript error on page
- `ServiceError` - Generic service error

## Selector Best Practices

1. **Prefer `data-testid` attributes** - These are stable identifiers meant for testing
2. **Use `aria-label` as fallback** - Accessibility attributes are relatively stable
3. **Add CSS class selectors as last resort** - Classes may change between deployments
4. **Always provide descriptions** - Helps with debugging and error messages

```typescript
const mySelector = selector('[data-testid="primary-choice"]')
  .withFallback('[aria-label="Primary choice"]')
  .withFallback('.primary-choice-btn')
  .withDescription('Primary choice button');
```

## Testing Your Adapter

### Unit Tests

Create tests in `electron-app/src/main/browser-automation/adapters/__tests__/`:

```typescript
// myservice-adapter.test.ts
import { describe, it, expect } from 'vitest';
import { MyServiceAdapter } from '../myservice/index.js';
import { ChatFeature } from '../types.js';

describe('MyServiceAdapter', () => {
  it('should have correct service ID', () => {
    const adapter = new MyServiceAdapter(null as any);
    expect(adapter.serviceId).toBe('myservice');
  });

  it('should support expected features', () => {
    const adapter = new MyServiceAdapter(null as any);
    expect(adapter.supports(ChatFeature.ChatHistory)).toBe(true);
    expect(adapter.supports(ChatFeature.WebSearch)).toBe(true);
  });

  it('should list available models', () => {
    const adapter = new MyServiceAdapter(null as any);
    const models = adapter.availableModels();
    expect(models.length).toBeGreaterThan(0);
    expect(models[0].id).toBeDefined();
  });
});
```

### Live Tests

For integration testing against real services, see the existing live test patterns in:

- `electron-app/src/main/browser-automation/adapters/__tests__/live-claude.test.ts`
- `electron-app/src/main/browser-automation/adapters/__tests__/live-chatgpt.test.ts`

## Summary

To create a new chat service adapter:

1. **Create directory structure** under `adapters/myservice/`
2. **Define selectors** in `selectors.ts` using the `selector()` utility
3. **Implement adapter class** extending `ChatServiceAdapter`
4. **Implement required methods**:
   - Selector methods (inputSelector, submitSelector, etc.)
   - `verifyLogin()` for authentication checking
   - `submitPrompt()` for the main interaction loop
   - `isStreaming()` and `stopGeneration()` for stream control
   - `enumerateMessages()` for message extraction
   - `listChats()`, `loadChat()`, `newChat()` for history management
5. **Register the adapter** in `adapters/index.ts`
6. **Write tests** to verify behavior

## Reference Files

- **Base adapter**: `electron-app/src/main/browser-automation/adapters/base-adapter.ts`
- **Types**: `electron-app/src/main/browser-automation/adapters/types.ts`
- **Errors**: `electron-app/src/main/browser-automation/adapters/errors.ts`
- **Selectors**: `electron-app/src/main/browser-automation/adapters/selector.ts`
- **Example adapters**:
  - Claude: `electron-app/src/main/browser-automation/adapters/claude/`
  - ChatGPT: `electron-app/src/main/browser-automation/adapters/chatgpt/`
  - Gemini: `electron-app/src/main/browser-automation/adapters/gemini/`
  - Grok: `electron-app/src/main/browser-automation/adapters/grok/`

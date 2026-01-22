# Chat Service Adapter Design Document

## Status: MUST IMPLEMENT

This document specifies the TypeScript architecture for chat-based AI service automation.
All implementers MUST follow this design. Deviations require explicit approval and
documentation updates.

## Overview

The chat service adapter system provides:

1. **Shared abstractions** for common operations across all chat services
2. **Capability discovery** to query what features a service supports
3. **Service-specific strongly-typed interfaces** for unique features
4. **Unified streaming model** that captures all service variations
5. **CLI interface** for invocation from Rust or other processes

## Architecture

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                         Rust CLI / External Process                          │
│   Invokes via CLI commands or JSON-RPC                                      │
└─────────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│                         CLI / RPC Interface Layer                            │
│   chat-automation submit --service chatgpt --prompt "..."                   │
│   chat-automation list-chats --service claude                               │
└─────────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│                       ChatServiceAdapter Interface                           │
│  ┌──────────────────┐  ┌────────────────────┐  ┌─────────────────────┐     │
│  │ ChatInterface    │  │ ChatHistoryProvider│  │  ChatCapabilities   │     │
│  └──────────────────┘  └────────────────────┘  └─────────────────────┘     │
└─────────────────────────────────────────────────────────────────────────────┘
                                    │
              ┌─────────────────────┼─────────────────────┐
              ▼                     ▼                     ▼
┌─────────────────────┐ ┌─────────────────────┐ ┌─────────────────────┐
│  ChatGptAdapter     │ │  ClaudeAdapter      │ │  GeminiAdapter      │
│  (Agent Mode, etc.) │ │  (Artifacts, etc.)  │ │  (Deep Research)    │
└─────────────────────┘ └─────────────────────┘ └─────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│                          PlaywrightManager                                   │
│   Electron + Playwright automation shell                                    │
│   Profile management, webview/frame handling                                │
└─────────────────────────────────────────────────────────────────────────────┘
```

## Core Interfaces

### 1. ChatFeature - Feature Enumeration

```typescript
/**
 * Features that may be supported by chat services.
 * Used for capability discovery and feature-gated operations.
 */
export enum ChatFeature {
  // === Response Modes ===
  /** Extended thinking/reasoning (Claude, Grok Think Mode) */
  ExtendedThinking = 'extended_thinking',
  /** Deep research with multi-step web search (Gemini, ChatGPT) */
  DeepResearch = 'deep_research',
  /** Agent mode for autonomous task execution (ChatGPT) */
  AgentMode = 'agent_mode',
  /** Web search integration */
  WebSearch = 'web_search',
  /** Code execution sandbox */
  CodeExecution = 'code_execution',

  // === Content Types ===
  /** Image generation (DALL-E, Grok Imagine) */
  ImageGeneration = 'image_generation',
  /** Video generation (Grok Imagine) */
  VideoGeneration = 'video_generation',
  /** File/document upload */
  FileUpload = 'file_upload',
  /** Voice input */
  VoiceInput = 'voice_input',

  // === UI Features ===
  /** Artifacts panel (Claude) */
  Artifacts = 'artifacts',
  /** Canvas/collaborative editing (ChatGPT, Gemini) */
  Canvas = 'canvas',
  /** Model selection */
  ModelSelection = 'model_selection',

  // === Integrations ===
  /** MCP server connections (Claude) */
  McpIntegration = 'mcp_integration',
  /** External service connections (Google Workspace, etc.) */
  ExternalIntegrations = 'external_integrations',

  // === History ===
  /** Chat history sidebar */
  ChatHistory = 'chat_history',
  /** Chat export functionality */
  ChatExport = 'chat_export',
  /** Chat sharing/publishing */
  ChatSharing = 'chat_sharing',
}
```

### 2. ChatCapabilities - Capability Discovery

```typescript
export interface ModelInfo {
  id: string;
  displayName: string;
  description?: string;
  /** Features specific to this model */
  modelFeatures: Set<ChatFeature>;
  /** Whether this model requires a paid tier */
  requiresPaid: boolean;
}

export interface TierInfo {
  tierName: string;
  isPaid: boolean;
  rateLimits?: RateLimits;
}

export interface RateLimits {
  messagesPerHour?: number;
  messagesPerDay?: number;
  thinkingBudget?: number;
}

/**
 * Capability discovery interface for chat services.
 */
export interface ChatCapabilities {
  /** Service identifier (e.g., 'chatgpt', 'claude', 'gemini', 'grok') */
  readonly serviceId: string;

  /** Human-readable service name */
  readonly displayName: string;

  /** Primary URL for this service */
  readonly primaryUrl: string;

  /** Check if a specific feature is supported */
  supports(feature: ChatFeature): boolean;

  /** Get all supported features */
  supportedFeatures(): Set<ChatFeature>;

  /** Get available models (if ModelSelection is supported) */
  availableModels(): ModelInfo[];

  /** Get current subscription tier limitations */
  tierInfo(): TierInfo | null;
}
```

### 3. Selector - DOM Element Targeting

```typescript
/**
 * Selector with fallback options for reliable element targeting.
 * Prefers data-testid and aria-label attributes for stability.
 */
export interface Selector {
  /** Primary selector (prefer data-testid or aria-label) */
  primary: string;
  /** Fallback selectors in priority order */
  fallbacks: string[];
  /** Human-readable description for debugging */
  description: string;
}

/**
 * Helper to create selectors with fluent API.
 */
export function selector(primary: string): SelectorBuilder {
  return new SelectorBuilder(primary);
}

export class SelectorBuilder implements Selector {
  primary: string;
  fallbacks: string[] = [];
  description: string = '';

  constructor(primary: string) {
    this.primary = primary;
  }

  withFallback(fallback: string): this {
    this.fallbacks.push(fallback);
    return this;
  }

  withDescription(desc: string): this {
    this.description = desc;
    return this;
  }

  /** Get all selectors to try in order */
  all(): string[] {
    return [this.primary, ...this.fallbacks];
  }

  /** Try to find element using selectors in order */
  async findOn(frame: Frame): Promise<ElementHandle | null> {
    for (const sel of this.all()) {
      const element = await frame.$(sel);
      if (element) return element;
    }
    return null;
  }

  /** Wait for element using selectors with fallback */
  async waitOn(frame: Frame, options?: { timeout?: number }): Promise<ElementHandle> {
    const timeout = options?.timeout ?? 10000;
    const startTime = Date.now();

    while (Date.now() - startTime < timeout) {
      for (const sel of this.all()) {
        const element = await frame.$(sel);
        if (element) return element;
      }
      await new Promise(resolve => setTimeout(resolve, 100));
    }

    throw new ChatError(
      'ElementNotFound',
      `Element not found: ${this.description || this.primary}`,
    );
  }
}
```

### 4. ChatInterface - Core Prompt/Response

```typescript
import { Frame, Page } from 'playwright';

export enum MessageRole {
  User = 'user',
  Assistant = 'assistant',
  System = 'system',
}

export interface ChatMessage {
  role: MessageRole;
  content: string;
  /** Message ID if available */
  id?: string;
  /** Timestamp if available */
  timestamp?: Date;
  /** Artifacts attached to this message (Claude) */
  artifacts?: ArtifactInfo[];
  /** Citations/sources (when web search is used) */
  citations?: Citation[];
}

export interface SubmitOptions {
  /** Wait timeout in milliseconds (default: 120000) */
  timeout?: number;
  /** Enable web search for this prompt */
  webSearch?: boolean;
  /** Enable extended thinking */
  extendedThinking?: boolean;
  /** Thinking token budget (service-specific) */
  thinkingBudget?: number;
}

export interface ChatResponse {
  content: string;
  messageId?: string;
  model?: string;
  /** Token usage if available */
  usage?: TokenUsage;
  /** Response duration in milliseconds */
  durationMs?: number;
  /** Artifacts generated (Claude) */
  artifacts?: ArtifactInfo[];
  /** Citations/sources */
  citations?: Citation[];
  /** Thinking content if extended thinking was enabled */
  thinkingContent?: string;
}

/**
 * Core interface for chat prompt submission and response handling.
 */
export interface ChatInterface extends ChatCapabilities {
  // === Selectors (service-specific) ===

  /** Selector for the prompt input element */
  inputSelector(): Selector;

  /** Selector for the submit/send button */
  submitSelector(): Selector;

  /** Selector for the stop generation button (if any) */
  stopSelector(): Selector | null;

  /** Selector for response message containers */
  responseContainerSelector(): Selector;

  /** Selector for messages by role */
  messageSelector(role: MessageRole): Selector;

  /** Selector for streaming indicator (e.g., typing animation, stop button) */
  streamingIndicatorSelector(): Selector | null;

  // === Core Operations ===

  /**
   * Submit a prompt and receive streaming events.
   * Returns an async generator that yields ChatStreamEvent.
   */
  submitPrompt(
    frame: Frame,
    prompt: string,
    options?: SubmitOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown>;

  /**
   * Submit a prompt and wait for complete response (non-streaming).
   * Convenience method that collects all stream events into a final response.
   */
  submitAndWait(frame: Frame, prompt: string, options?: SubmitOptions): Promise<ChatResponse>;

  /** Check if a response is currently being generated */
  isStreaming(frame: Frame): Promise<boolean>;

  /** Stop the current generation */
  stopGeneration(frame: Frame): Promise<void>;

  /** Get all messages visible in the current chat */
  enumerateMessages(frame: Frame): Promise<ChatMessage[]>;

  /** Get the most recent assistant message */
  lastResponse(frame: Frame): Promise<ChatMessage | null>;

  // === Model Selection (if supported) ===

  /** Select a specific model */
  selectModel(frame: Frame, modelId: string): Promise<void>;

  /** Get the currently selected model */
  currentModel(frame: Frame): Promise<string | null>;

  // === Feature Activation (shared features) ===

  /** Enable or disable web search for the next prompt */
  setWebSearch(frame: Frame, enabled: boolean): Promise<void>;

  /** Enable or disable extended thinking for the next prompt */
  setExtendedThinking(frame: Frame, enabled: boolean, budget?: number): Promise<void>;

  /** Start a deep research session */
  startDeepResearch(
    frame: Frame,
    query: string,
    options?: DeepResearchOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown>;
}
```

### 5. ChatHistoryProvider - History Management

```typescript
export interface ListChatsOptions {
  /** Maximum number of chats to return */
  limit?: number;
  /** Offset for pagination (if supported) */
  offset?: number;
  /** Filter by date range */
  after?: Date;
  before?: Date;
  /** Search query (if supported) */
  search?: string;
}

export interface ChatSummary {
  /** Unique identifier for the chat */
  id: string;
  /** Chat title (may be auto-generated from first message) */
  title?: string;
  /** Preview of the first/last message */
  preview?: string;
  /** When the chat was created */
  createdAt?: Date;
  /** When the chat was last updated */
  updatedAt?: Date;
  /** Number of messages (if known) */
  messageCount?: number;
  /** Model used in this chat (if known) */
  model?: string;
  /** URL to this chat */
  url?: string;
}

export interface ExportFormat {
  type: 'json' | 'markdown' | 'html' | 'pdf';
}

export interface ExportedChat {
  format: ExportFormat;
  content: string | Buffer;
  filename: string;
}

export interface ShareOptions {
  /** Whether to include full conversation */
  includeFullConversation?: boolean;
  /** Expiration time for share link */
  expiresAt?: Date;
}

export interface ShareResult {
  url: string;
  expiresAt?: Date;
}

/**
 * Interface for managing chat history.
 */
export interface ChatHistoryProvider extends ChatCapabilities {
  // === Selectors ===

  /** Selector for the chat history sidebar/container */
  sidebarSelector(): Selector;

  /** Selector for individual chat items in the sidebar */
  chatItemSelector(): Selector;

  /** Selector for the "new chat" button */
  newChatSelector(): Selector;

  // === Operations ===

  /** List available chat sessions from the sidebar */
  listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]>;

  /**
   * Load a specific chat by ID.
   * Returns a ChatSession that provides access to the chat's messages
   * and the ChatInterface for sending new messages.
   */
  loadChat(frame: Frame, chatId: string): Promise<ChatSession>;

  /** Create a new chat session */
  newChat(frame: Frame): Promise<ChatSession>;

  /** Delete a chat */
  deleteChat(frame: Frame, chatId: string): Promise<void>;

  /** Rename a chat */
  renameChat(frame: Frame, chatId: string, newTitle: string): Promise<void>;

  /** Export a chat (if ChatExport is supported) */
  exportChat(frame: Frame, chatId: string, format: ExportFormat): Promise<ExportedChat>;

  /** Share a chat (if ChatSharing is supported) */
  shareChat(frame: Frame, chatId: string, options?: ShareOptions): Promise<ShareResult>;
}

/**
 * A loaded chat session with message access.
 */
export class ChatSession {
  readonly id: string;
  readonly title: string | null;
  readonly serviceId: string;
  readonly url: string;
  private _messages: ChatMessage[];
  private adapter: ChatServiceAdapter;
  private frame: Frame;

  constructor(
    id: string,
    title: string | null,
    serviceId: string,
    url: string,
    messages: ChatMessage[],
    adapter: ChatServiceAdapter,
    frame: Frame,
  ) {
    this.id = id;
    this.title = title;
    this.serviceId = serviceId;
    this.url = url;
    this._messages = messages;
    this.adapter = adapter;
    this.frame = frame;
  }

  /** Get loaded messages */
  messages(): ChatMessage[] {
    return this._messages;
  }

  /** Refresh messages from the page */
  async refreshMessages(): Promise<void> {
    this._messages = await this.adapter.enumerateMessages(this.frame);
  }

  /** Submit a prompt in this session */
  submitPrompt(
    prompt: string,
    options?: SubmitOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    return this.adapter.submitPrompt(this.frame, prompt, options);
  }

  /** Submit and wait for complete response */
  submitAndWait(prompt: string, options?: SubmitOptions): Promise<ChatResponse> {
    return this.adapter.submitAndWait(this.frame, prompt, options);
  }
}
```

### 6. Streaming Event Model

```typescript
/**
 * Unified streaming events for chat interfaces.
 * These events capture all variations across different services.
 */
export type ChatStreamEvent =
  // === Lifecycle Events ===
  | {
      event: 'started';
      messageId?: string;
      model?: string;
      timestamp: Date;
    }
  | {
      event: 'completed';
      messageId?: string;
      usage?: TokenUsage;
      durationMs?: number;
    }
  | {
      event: 'failed';
      error: string;
      errorCode?: string;
      recoverable: boolean;
    }

  // === Thinking/Reasoning Events ===
  | {
      event: 'thinking_delta';
      content: string;
      /** Whether this is summarized (Claude 4) or full thinking */
      summarized: boolean;
    }
  | {
      event: 'thinking_complete';
      tokenCount?: number;
      durationMs?: number;
    }

  // === Research Events (Deep Research) ===
  | {
      event: 'research_plan_created';
      steps: ResearchStep[];
      estimatedDurationMs?: number;
    }
  | {
      event: 'research_step_update';
      stepIndex: number;
      status: ResearchStepStatus;
      detail?: string;
    }
  | {
      event: 'research_source';
      url: string;
      title?: string;
      snippet?: string;
      relevance?: number;
    }

  // === Response Content Events ===
  | {
      event: 'text_delta';
      content: string;
    }
  | {
      event: 'code_block_start';
      language?: string;
      filename?: string;
    }
  | {
      event: 'code_delta';
      content: string;
    }
  | {
      event: 'code_block_end';
    }

  // === Tool/Function Events ===
  | {
      event: 'tool_call_start';
      toolId: string;
      toolName: string;
      arguments: unknown;
    }
  | {
      event: 'tool_call_end';
      toolId: string;
      result: unknown;
      success: boolean;
    }

  // === Artifact Events (Claude) ===
  | {
      event: 'artifact_start';
      artifactId: string;
      artifactType: ArtifactType;
      title?: string;
    }
  | {
      event: 'artifact_delta';
      artifactId: string;
      content: string;
    }
  | {
      event: 'artifact_end';
      artifactId: string;
    }

  // === Image/Media Events ===
  | {
      event: 'image_generation_start';
      prompt: string;
      count: number;
    }
  | {
      event: 'image_generated';
      url: string;
      index: number;
      revisedPrompt?: string;
    }

  // === Citation Events ===
  | {
      event: 'citation';
      index: number;
      url: string;
      title?: string;
      snippet?: string;
    };

export interface ResearchStep {
  index: number;
  description: string;
  query?: string;
}

export type ResearchStepStatus = 'pending' | 'in_progress' | 'completed' | 'failed' | 'skipped';

export type ArtifactType =
  | { type: 'code'; language: string }
  | { type: 'document' }
  | { type: 'html' }
  | { type: 'svg' }
  | { type: 'mermaid' }
  | { type: 'react' }
  | { type: 'markdown' }
  | { type: 'other'; name: string };

export interface ArtifactInfo {
  id: string;
  artifactType: ArtifactType;
  title?: string;
  content?: string;
}

export interface TokenUsage {
  inputTokens?: number;
  outputTokens?: number;
  thinkingTokens?: number;
  cacheReadTokens?: number;
  cacheWriteTokens?: number;
}

export interface Citation {
  index: number;
  url: string;
  title?: string;
  snippet?: string;
}

export interface DeepResearchOptions {
  /** Maximum research duration in milliseconds */
  maxDurationMs?: number;
  /** Maximum number of sources to include */
  maxSources?: number;
}
```

### 7. ChatServiceAdapter - Combined Base Class

```typescript
import { Frame } from 'playwright';
import { PlaywrightManager, AutomationContext } from '../playwright-manager';

/**
 * Login status result from verify_login.
 */
export type LoginStatus =
  | { status: 'authenticated'; username?: string; tier?: string }
  | { status: 'not_authenticated' }
  | { status: 'unknown' };

/**
 * Abstract base class for chat service adapters.
 * Combines ChatCapabilities, ChatInterface, and ChatHistoryProvider.
 */
export abstract class ChatServiceAdapter
  implements ChatCapabilities, ChatInterface, ChatHistoryProvider
{
  protected playwrightManager: PlaywrightManager;

  constructor(playwrightManager: PlaywrightManager) {
    this.playwrightManager = playwrightManager;
  }

  // === ChatCapabilities (abstract) ===
  abstract readonly serviceId: string;
  abstract readonly displayName: string;
  abstract readonly primaryUrl: string;
  abstract supports(feature: ChatFeature): boolean;
  abstract supportedFeatures(): Set<ChatFeature>;
  abstract availableModels(): ModelInfo[];
  tierInfo(): TierInfo | null {
    return null;
  }

  // === Authentication ===
  abstract verifyLogin(frame: Frame): Promise<LoginStatus>;

  // === Selectors (abstract) ===
  abstract inputSelector(): Selector;
  abstract submitSelector(): Selector;
  abstract stopSelector(): Selector | null;
  abstract responseContainerSelector(): Selector;
  abstract messageSelector(role: MessageRole): Selector;
  abstract streamingIndicatorSelector(): Selector | null;
  abstract sidebarSelector(): Selector;
  abstract chatItemSelector(): Selector;
  abstract newChatSelector(): Selector;

  // === ChatInterface implementation ===
  abstract submitPrompt(
    frame: Frame,
    prompt: string,
    options?: SubmitOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown>;

  async submitAndWait(
    frame: Frame,
    prompt: string,
    options?: SubmitOptions,
  ): Promise<ChatResponse> {
    const events: ChatStreamEvent[] = [];
    for await (const event of this.submitPrompt(frame, prompt, options)) {
      events.push(event);
    }
    return this.collectResponse(events);
  }

  /** Collect stream events into a ChatResponse */
  protected collectResponse(events: ChatStreamEvent[]): ChatResponse {
    let content = '';
    let thinkingContent = '';
    let messageId: string | undefined;
    let model: string | undefined;
    let usage: TokenUsage | undefined;
    let durationMs: number | undefined;
    const artifacts: ArtifactInfo[] = [];
    const citations: Citation[] = [];

    for (const event of events) {
      switch (event.event) {
        case 'started':
          messageId = event.messageId;
          model = event.model;
          break;
        case 'text_delta':
          content += event.content;
          break;
        case 'thinking_delta':
          thinkingContent += event.content;
          break;
        case 'completed':
          usage = event.usage;
          durationMs = event.durationMs;
          break;
        case 'artifact_end':
          // Artifact info would be collected during artifact_start/delta
          break;
        case 'citation':
          citations.push({
            index: event.index,
            url: event.url,
            title: event.title,
            snippet: event.snippet,
          });
          break;
      }
    }

    return {
      content,
      messageId,
      model,
      usage,
      durationMs,
      artifacts: artifacts.length > 0 ? artifacts : undefined,
      citations: citations.length > 0 ? citations : undefined,
      thinkingContent: thinkingContent || undefined,
    };
  }

  abstract isStreaming(frame: Frame): Promise<boolean>;
  abstract stopGeneration(frame: Frame): Promise<void>;
  abstract enumerateMessages(frame: Frame): Promise<ChatMessage[]>;

  async lastResponse(frame: Frame): Promise<ChatMessage | null> {
    const messages = await this.enumerateMessages(frame);
    for (let i = messages.length - 1; i >= 0; i--) {
      if (messages[i].role === MessageRole.Assistant) {
        return messages[i];
      }
    }
    return null;
  }

  async selectModel(frame: Frame, modelId: string): Promise<void> {
    if (!this.supports(ChatFeature.ModelSelection)) {
      throw new ChatError('FeatureNotSupported', 'Model selection not supported');
    }
    throw new ChatError('NotImplemented', 'selectModel');
  }

  async currentModel(frame: Frame): Promise<string | null> {
    return null;
  }

  async setWebSearch(frame: Frame, enabled: boolean): Promise<void> {
    if (!this.supports(ChatFeature.WebSearch)) {
      throw new ChatError('FeatureNotSupported', 'Web search not supported');
    }
    throw new ChatError('NotImplemented', 'setWebSearch');
  }

  async setExtendedThinking(frame: Frame, enabled: boolean, budget?: number): Promise<void> {
    if (!this.supports(ChatFeature.ExtendedThinking)) {
      throw new ChatError('FeatureNotSupported', 'Extended thinking not supported');
    }
    throw new ChatError('NotImplemented', 'setExtendedThinking');
  }

  async *startDeepResearch(
    frame: Frame,
    query: string,
    options?: DeepResearchOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    if (!this.supports(ChatFeature.DeepResearch)) {
      throw new ChatError('FeatureNotSupported', 'Deep research not supported');
    }
    throw new ChatError('NotImplemented', 'startDeepResearch');
  }

  // === ChatHistoryProvider implementation ===
  abstract listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]>;
  abstract loadChat(frame: Frame, chatId: string): Promise<ChatSession>;
  abstract newChat(frame: Frame): Promise<ChatSession>;

  async deleteChat(frame: Frame, chatId: string): Promise<void> {
    throw new ChatError('NotImplemented', 'deleteChat');
  }

  async renameChat(frame: Frame, chatId: string, newTitle: string): Promise<void> {
    throw new ChatError('NotImplemented', 'renameChat');
  }

  async exportChat(frame: Frame, chatId: string, format: ExportFormat): Promise<ExportedChat> {
    if (!this.supports(ChatFeature.ChatExport)) {
      throw new ChatError('FeatureNotSupported', 'Chat export not supported');
    }
    throw new ChatError('NotImplemented', 'exportChat');
  }

  async shareChat(frame: Frame, chatId: string, options?: ShareOptions): Promise<ShareResult> {
    if (!this.supports(ChatFeature.ChatSharing)) {
      throw new ChatError('FeatureNotSupported', 'Chat sharing not supported');
    }
    throw new ChatError('NotImplemented', 'shareChat');
  }

  // === Utility Methods ===

  /**
   * Navigate to this service's primary URL and wait for load.
   */
  async navigateToService(frame: Frame): Promise<void> {
    await frame.goto(this.primaryUrl, { waitUntil: 'domcontentloaded' });
  }

  /**
   * Type text into the input field.
   * Handles both regular inputs and contenteditable divs.
   */
  protected async typeIntoInput(frame: Frame, text: string): Promise<void> {
    const selector = this.inputSelector();
    const input = await selector.waitOn(frame);

    // Check if it's contenteditable
    const isContentEditable = await input.evaluate(el => el.getAttribute('contenteditable'));

    if (isContentEditable === 'true') {
      // For contenteditable, focus and type
      await input.focus();
      await frame.keyboard.type(text);
    } else {
      // For regular inputs, use fill
      await input.fill(text);
    }
  }

  /**
   * Click the submit button.
   */
  protected async clickSubmit(frame: Frame): Promise<void> {
    const selector = this.submitSelector();
    const button = await selector.waitOn(frame);
    await button.click();
  }

  /**
   * Wait for streaming to complete.
   */
  protected async waitForStreamingComplete(
    frame: Frame,
    timeoutMs: number = 120000,
  ): Promise<void> {
    const startTime = Date.now();
    const indicator = this.streamingIndicatorSelector();

    while (Date.now() - startTime < timeoutMs) {
      const streaming = await this.isStreaming(frame);
      if (!streaming) return;
      await new Promise(resolve => setTimeout(resolve, 200));
    }

    throw new ChatError('Timeout', 'Streaming did not complete in time');
  }
}
```

### 8. Error Handling

```typescript
export type ChatErrorCode =
  | 'FeatureNotSupported'
  | 'NotImplemented'
  | 'NotAuthenticated'
  | 'SessionExpired'
  | 'RateLimited'
  | 'ElementNotFound'
  | 'Timeout'
  | 'NavigationFailed'
  | 'StreamingError'
  | 'PageError'
  | 'ServiceError';

export class ChatError extends Error {
  readonly code: ChatErrorCode;
  readonly details?: Record<string, unknown>;

  constructor(code: ChatErrorCode, message: string, details?: Record<string, unknown>) {
    super(message);
    this.name = 'ChatError';
    this.code = code;
    this.details = details;
  }

  static featureNotSupported(feature: ChatFeature): ChatError {
    return new ChatError('FeatureNotSupported', `Feature not supported: ${feature}`);
  }

  static notAuthenticated(): ChatError {
    return new ChatError('NotAuthenticated', 'Not authenticated');
  }

  static timeout(operation: string): ChatError {
    return new ChatError('Timeout', `Timeout waiting for ${operation}`);
  }

  static elementNotFound(selector: string): ChatError {
    return new ChatError('ElementNotFound', `Element not found: ${selector}`);
  }
}
```

## Service-Specific Interfaces

Each service has a strongly-typed interface for its unique features:

```typescript
// === ChatGPT-Specific ===

export interface GptInfo {
  id: string;
  name: string;
  description?: string;
  author?: string;
}

export interface ChatGptService extends ChatServiceAdapter {
  /** Enable Agent Mode for autonomous task execution */
  setAgentMode(frame: Frame, enabled: boolean): Promise<void>;

  /** Enable Canvas mode for collaborative editing */
  openCanvas(frame: Frame): Promise<void>;

  /** Switch to Codex interface */
  openCodex(frame: Frame): Promise<void>;

  /** Get available GPTs/custom agents */
  listGpts(frame: Frame): Promise<GptInfo[]>;

  /** Select a GPT */
  selectGpt(frame: Frame, gptId: string): Promise<void>;
}

// === Claude-Specific ===

export interface ProjectInfo {
  id: string;
  name: string;
  description?: string;
}

export interface McpServerInfo {
  id: string;
  name: string;
  status: 'connected' | 'disconnected' | 'error';
}

export interface ClaudeService extends ChatServiceAdapter {
  /** Set extended thinking budget */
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

// === Gemini-Specific ===

export type GeminiMode = 'fast' | 'quality' | 'creative';

export type GoogleService = 'gmail' | 'drive' | 'calendar' | 'docs';

export interface GemInfo {
  id: string;
  name: string;
  description?: string;
}

export interface GeminiResearchOptions extends DeepResearchOptions {
  /** Run research in background */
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

// === Grok-Specific ===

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
```

## CLI Interface

The adapters are invoked from Rust via a CLI interface:

```typescript
// cli/index.ts

import { program } from 'commander';
import { ChatGptAdapter } from '../adapters/chatgpt';
import { ClaudeAdapter } from '../adapters/claude';
import { GeminiAdapter } from '../adapters/gemini';
import { GrokAdapter } from '../adapters/grok';
import { playwrightManager } from '../playwright-manager';

const adapters = {
  chatgpt: ChatGptAdapter,
  claude: ClaudeAdapter,
  gemini: GeminiAdapter,
  grok: GrokAdapter,
};

program.name('chat-automation').description('Chat service automation CLI').version('1.0.0');

program
  .command('verify-login')
  .description('Verify login status for a service')
  .requiredOption('-s, --service <service>', 'Service ID (chatgpt, claude, gemini, grok)')
  .requiredOption('-p, --profile <profile>', 'Browser profile name')
  .action(async options => {
    const AdapterClass = adapters[options.service as keyof typeof adapters];
    if (!AdapterClass) {
      console.error(`Unknown service: ${options.service}`);
      process.exit(1);
    }

    const adapter = new AdapterClass(playwrightManager);
    const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

    const status = await adapter.verifyLogin(webview);
    console.log(JSON.stringify(status));

    await playwrightManager.shutdown();
  });

program
  .command('submit')
  .description('Submit a prompt to a chat service')
  .requiredOption('-s, --service <service>', 'Service ID')
  .requiredOption('-p, --profile <profile>', 'Browser profile name')
  .requiredOption('--prompt <prompt>', 'Prompt text')
  .option('--stream', 'Stream events to stdout')
  .option('--web-search', 'Enable web search')
  .option('--extended-thinking', 'Enable extended thinking')
  .action(async options => {
    // Implementation...
  });

program
  .command('list-chats')
  .description('List chat history')
  .requiredOption('-s, --service <service>', 'Service ID')
  .requiredOption('-p, --profile <profile>', 'Browser profile name')
  .option('--limit <n>', 'Maximum chats to return', parseInt)
  .action(async options => {
    // Implementation...
  });

// ... more commands

program.parse();
```

## DOM Observation Strategy

For streaming observation, implementations use MutationObserver:

```typescript
/**
 * Observe DOM mutations for streaming content.
 * Returns an async generator that yields content deltas.
 */
async function* observeStreaming(
  frame: Frame,
  containerSelector: string,
): AsyncGenerator<string, void, unknown> {
  // Inject observer script
  const observerId = `observer_${Date.now()}`;

  await frame.evaluate(
    ({ selector, id }) => {
      const container = document.querySelector(selector);
      if (!container) return;

      const events: string[] = [];
      (window as any)[id] = events;

      const observer = new MutationObserver(mutations => {
        for (const mutation of mutations) {
          if (mutation.type === 'childList') {
            for (const node of mutation.addedNodes) {
              if (node.nodeType === Node.TEXT_NODE) {
                events.push(node.textContent || '');
              }
            }
          } else if (mutation.type === 'characterData') {
            events.push(mutation.target.textContent || '');
          }
        }
      });

      observer.observe(container, {
        childList: true,
        subtree: true,
        characterData: true,
      });

      (window as any)[`${id}_stop`] = () => observer.disconnect();
    },
    { selector: containerSelector, id: observerId },
  );

  // Poll for events
  try {
    while (true) {
      const events = await frame.evaluate(id => {
        const arr = (window as any)[id] as string[];
        const result = [...arr];
        arr.length = 0;
        return result;
      }, observerId);

      for (const content of events) {
        yield content;
      }

      // Check if streaming is complete
      const stopButton = await frame.$('[data-testid="stop-button"]');
      if (!stopButton) break;

      await new Promise(resolve => setTimeout(resolve, 50));
    }
  } finally {
    // Cleanup
    await frame.evaluate(id => {
      const stop = (window as any)[`${id}_stop`];
      if (stop) stop();
      delete (window as any)[id];
      delete (window as any)[`${id}_stop`];
    }, observerId);
  }
}
```

## Testing Strategy

Each implementation must provide Playwright tests:

1. **Selector tests** - Verify selectors find expected elements
2. **Capability tests** - Verify feature support flags are accurate
3. **Mock integration tests** - Test against mock chat service
4. **Live integration tests** (optional) - Test against real service with auth

Test files are located in `electron-app/tests/` using Playwright test framework:

```typescript
// tests/chatgpt-adapter.spec.ts
import { test, expect } from '@playwright/test';
import { ChatGptAdapter } from '../src/main/browser-automation/adapters/chatgpt';
import { playwrightManager } from '../src/main/browser-automation/playwright-manager';

test.describe('ChatGPT Adapter', () => {
  test('verify login detects authenticated state', async () => {
    const adapter = new ChatGptAdapter(playwrightManager);
    const { webview } = await playwrightManager.createAutomationContext(adapter.primaryUrl);

    const status = await adapter.verifyLogin(webview);
    // Test may skip if no profile available
    expect(['authenticated', 'not_authenticated']).toContain(status.status);
  });

  // ... more tests
});
```

## File Organization

```
electron-app/src/main/browser-automation/
├── playwright-manager.ts          # Existing - manages Electron + Playwright
├── automation-shell.ts            # Existing - creates automation window
├── test-harness.ts               # Existing - test utilities
└── adapters/
    ├── index.ts                   # Re-exports all adapters
    ├── types.ts                   # Shared types (ChatStreamEvent, etc.)
    ├── errors.ts                  # ChatError class
    ├── selector.ts                # Selector utility class
    ├── base-adapter.ts            # ChatServiceAdapter base class
    ├── chatgpt/
    │   ├── index.ts               # ChatGptAdapter class
    │   ├── selectors.ts           # ChatGPT-specific selectors
    │   └── service.ts             # ChatGptService implementation
    ├── claude/
    │   ├── index.ts               # ClaudeAdapter class
    │   ├── selectors.ts           # Claude-specific selectors
    │   └── service.ts             # ClaudeService implementation
    ├── gemini/
    │   └── ...
    ├── grok/
    │   └── ...
    ├── cli/
    │   └── index.ts               # CLI entry point
    └── docs/
        ├── ChatServiceAdapter-Design.md  # This document
        ├── ChatGPT-Adapter.md            # ChatGPT implementation spec
        ├── Claude-Adapter.md             # Claude implementation spec
        ├── Gemini-Adapter.md             # Gemini implementation spec
        └── Grok-Adapter.md               # Grok implementation spec

electron-app/tests/
├── chatgpt-adapter.spec.ts        # ChatGPT adapter tests
├── claude-adapter.spec.ts         # Claude adapter tests
├── gemini-adapter.spec.ts         # Gemini adapter tests
├── grok-adapter.spec.ts           # Grok adapter tests
└── mock-chat-service/             # Mock service for testing
    └── ...
```

## References

- [Cloud-Automation.status.md](../../../../../../specs/Public/Cloud-Automation.status.md) - Overall status tracking
- [ChatGPT.status.md](../../../../../../specs/Public/Cloud-Providers/ChatGPT.status.md) - ChatGPT milestones
- [Claude-Code-Web.status.md](../../../../../../specs/Public/Cloud-Providers/Claude-Code-Web.status.md) - Claude milestones
- [Gemini.status.md](../../../../../../specs/Public/Cloud-Providers/Gemini.status.md) - Gemini milestones
- [Grok.status.md](../../../../../../specs/Public/Cloud-Providers/Grok.status.md) - Grok milestones
- [PlaywrightManager](../playwright-manager.ts) - Existing Playwright orchestration

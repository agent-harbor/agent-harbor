/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Base adapter class and interfaces for chat service automation.
 * Provides the abstract foundation that all chat service adapters must implement.
 *
 * Architecture:
 * - ChatCapabilities: Describes what features a service supports
 * - ChatInterface: Core prompt/response operations
 * - ChatHistoryProvider: Chat history management operations
 * - ChatServiceAdapter: Abstract base class combining all interfaces
 * - ChatSession: Represents a loaded chat session
 *
 * @see docs/ChatServiceAdapter.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
 */

import type { Frame } from 'playwright';
import { ChatError } from './errors.js';
import type { Selector, SelectorBuilder } from './selector.js';
import type { AutomationBrowserRuntime } from './runtime.js';
import { detectAutomationBrowserRuntime } from './runtime.js';
import {
  type ChatCapabilities,
  type ChatFeature,
  type ModelInfo,
  type TierInfo,
  MessageRole,
  type ChatMessage,
  type SubmitOptions,
  type ChatResponse,
  type ChatStreamEvent,
  type TokenUsage,
  type Citation,
  type ArtifactInfo,
  type DeepResearchOptions,
  type ListChatsOptions,
  type ChatSummary,
  type RawThreadSummary,
  type ConversationTurn,
  type ExportFormat,
  type ExportedChat,
  type ShareOptions,
  type ShareResult,
  type LoginStatus,
  type VerifyLoginOptions,
  type UsageRecord,
} from './types.js';

// Re-export MessageRole for convenience since it's needed for selectors
export { MessageRole };

/**
 * Core interface for chat prompt submission and response handling.
 * Defines the operations needed to interact with a chat service.
 */
export interface ChatInterface extends ChatCapabilities {
  // === Selectors (service-specific) ===

  /**
   * Selector for the prompt input element.
   * This may be a textarea, input, or contenteditable div.
   */
  inputSelector(): Selector;

  /**
   * Selector for the submit/send button.
   */
  submitSelector(): Selector;

  /**
   * Selector for the stop generation button (if any).
   * Returns null if the service doesn't have a stop button.
   */
  stopSelector(): Selector | null;

  /**
   * Selector for response message containers.
   * Used to find the container that holds response content.
   */
  responseContainerSelector(): Selector;

  /**
   * Selector for messages by role.
   * Used to enumerate messages in a chat.
   *
   * @param role - The role to select messages for
   */
  messageSelector(role: MessageRole): Selector;

  /**
   * Selector for streaming indicator (e.g., typing animation, stop button).
   * Returns null if the service doesn't have an indicator.
   */
  streamingIndicatorSelector(): Selector | null;

  // === Core Operations ===

  /**
   * Submit a prompt and receive streaming events.
   * Returns an async generator that yields ChatStreamEvent.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param prompt - The text prompt to submit
   * @param options - Optional submit options (timeout, features)
   * @yields ChatStreamEvent objects as the response streams
   */
  submitPrompt(
    frame: Frame,
    prompt: string,
    options?: SubmitOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown>;

  /**
   * Submit a prompt and wait for complete response (non-streaming).
   * Convenience method that collects all stream events into a final response.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param prompt - The text prompt to submit
   * @param options - Optional submit options
   * @returns The complete response
   */
  submitAndWait(frame: Frame, prompt: string, options?: SubmitOptions): Promise<ChatResponse>;

  /**
   * Check if a response is currently being generated.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @returns True if streaming is in progress
   */
  isStreaming(frame: Frame): Promise<boolean>;

  /**
   * Stop the current generation.
   *
   * @param frame - The Playwright Frame containing the chat UI
   */
  stopGeneration(frame: Frame): Promise<void>;

  /**
   * Get all messages visible in the current chat.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @returns Array of ChatMessage objects
   */
  enumerateMessages(frame: Frame): Promise<ChatMessage[]>;

  /**
   * Get the most recent assistant message.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @returns The last assistant message, or null if none
   */
  lastResponse(frame: Frame): Promise<ChatMessage | null>;

  // === Model Selection (if supported) ===

  /**
   * Select a specific model.
   * Throws FeatureNotSupported if ModelSelection is not supported.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param modelId - ID of the model to select
   */
  selectModel(frame: Frame, modelId: string): Promise<void>;

  /**
   * Get the currently selected model.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @returns Model ID or null if unknown
   */
  currentModel(frame: Frame): Promise<string | null>;

  // === Feature Activation (shared features) ===

  /**
   * Enable or disable web search for the next prompt.
   * Throws FeatureNotSupported if WebSearch is not supported.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param enabled - Whether to enable web search
   */
  setWebSearch(frame: Frame, enabled: boolean): Promise<void>;

  /**
   * Enable or disable extended thinking for the next prompt.
   * Throws FeatureNotSupported if ExtendedThinking is not supported.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param enabled - Whether to enable extended thinking
   * @param budget - Optional token budget for thinking
   */
  setExtendedThinking(frame: Frame, enabled: boolean, budget?: number): Promise<void>;

  /**
   * Start a deep research session.
   * Throws FeatureNotSupported if DeepResearch is not supported.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param query - The research query
   * @param options - Optional research options
   * @yields ChatStreamEvent objects as research progresses
   */
  startDeepResearch(
    frame: Frame,
    query: string,
    options?: DeepResearchOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown>;
}

/**
 * Interface for managing chat history.
 * Defines operations for listing, loading, and managing chat sessions.
 */
export interface ChatHistoryProvider extends ChatCapabilities {
  // === Selectors ===

  /**
   * Selector for the chat history sidebar/container.
   */
  sidebarSelector(): Selector;

  /**
   * Selector for individual chat items in the sidebar.
   */
  chatItemSelector(): Selector;

  /**
   * Selector for the "new chat" button.
   */
  newChatSelector(): Selector;

  // === Operations ===

  /**
   * List available chat sessions from the sidebar.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param options - Optional listing options (limit, search, etc.)
   * @returns Array of chat summaries
   */
  listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]>;

  /**
   * Load a specific chat by ID.
   * Returns a ChatSession that provides access to the chat's messages
   * and the ChatInterface for sending new messages.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param chatId - ID of the chat to load
   * @returns A ChatSession for the loaded chat
   */
  loadChat(frame: Frame, chatId: string): Promise<ChatSession>;

  /**
   * Create a new chat session.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @returns A ChatSession for the new chat
   */
  newChat(frame: Frame): Promise<ChatSession>;

  /**
   * Delete a chat.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param chatId - ID of the chat to delete
   */
  deleteChat(frame: Frame, chatId: string): Promise<void>;

  /**
   * Rename a chat.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param chatId - ID of the chat to rename
   * @param newTitle - New title for the chat
   */
  renameChat(frame: Frame, chatId: string, newTitle: string): Promise<void>;

  /**
   * Export a chat (if ChatExport is supported).
   * Throws FeatureNotSupported if ChatExport is not supported.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param chatId - ID of the chat to export
   * @param format - Export format (json, markdown, html, pdf)
   * @returns The exported chat content
   */
  exportChat(frame: Frame, chatId: string, format: ExportFormat): Promise<ExportedChat>;

  /**
   * Share a chat (if ChatSharing is supported).
   * Throws FeatureNotSupported if ChatSharing is not supported.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param chatId - ID of the chat to share
   * @param options - Optional share options
   * @returns Share result with URL
   */
  shareChat(frame: Frame, chatId: string, options?: ShareOptions): Promise<ShareResult>;
}

/**
 * A loaded chat session with message access.
 * Provides a convenient interface for interacting with a specific chat.
 */
export class ChatSession {
  /** Unique identifier for this chat */
  readonly id: string;

  /** Title of the chat (may be null for new chats) */
  readonly title: string | null;

  /** Service ID (e.g., 'chatgpt', 'claude') */
  readonly serviceId: string;

  /** URL of this chat */
  readonly url: string;

  /** Loaded messages in this chat */
  private _messages: ChatMessage[];

  /** The adapter for this chat */
  private adapter: ChatServiceAdapter;

  /** The frame containing the chat UI */
  private frame: Frame;

  /**
   * Create a new ChatSession.
   *
   * @param id - Unique identifier for the chat
   * @param title - Title of the chat
   * @param serviceId - Service ID
   * @param url - URL of the chat
   * @param messages - Initial messages
   * @param adapter - The adapter for this service
   * @param frame - The Playwright Frame
   */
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

  /**
   * Get loaded messages.
   *
   * @returns Array of messages in this chat
   */
  messages(): ChatMessage[] {
    return [...this._messages];
  }

  /**
   * Refresh messages from the page.
   * Updates the internal message list from the current page state.
   */
  async refreshMessages(): Promise<void> {
    this._messages = await this.adapter.enumerateMessages(this.frame);
  }

  /**
   * Submit a prompt in this session.
   *
   * @param prompt - The text prompt to submit
   * @param options - Optional submit options
   * @yields ChatStreamEvent objects as the response streams
   */
  submitPrompt(
    prompt: string,
    options?: SubmitOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    return this.adapter.submitPrompt(this.frame, prompt, options);
  }

  /**
   * Submit and wait for complete response.
   *
   * @param prompt - The text prompt to submit
   * @param options - Optional submit options
   * @returns The complete response
   */
  submitAndWait(prompt: string, options?: SubmitOptions): Promise<ChatResponse> {
    return this.adapter.submitAndWait(this.frame, prompt, options);
  }

  /**
   * Get the last assistant response in this session.
   *
   * @returns The last assistant message, or null if none
   */
  async lastResponse(): Promise<ChatMessage | null> {
    return this.adapter.lastResponse(this.frame);
  }

  /**
   * Check if a response is currently streaming.
   *
   * @returns True if streaming is in progress
   */
  async isStreaming(): Promise<boolean> {
    return this.adapter.isStreaming(this.frame);
  }

  /**
   * Stop the current generation.
   */
  async stopGeneration(): Promise<void> {
    return this.adapter.stopGeneration(this.frame);
  }
}

/**
 * Abstract base class for chat service adapters.
 * Combines ChatCapabilities, ChatInterface, and ChatHistoryProvider.
 *
 * Subclasses must implement all abstract methods to provide
 * service-specific functionality.
 */
export abstract class ChatServiceAdapter
  implements ChatCapabilities, ChatInterface, ChatHistoryProvider
{
  protected readonly runtimeContext: AutomationBrowserRuntime;

  /**
   * Create a new ChatServiceAdapter.
   */
  constructor(runtimeContext?: AutomationBrowserRuntime) {
    this.runtimeContext = runtimeContext ?? detectAutomationBrowserRuntime();
  }

  /**
   * Return the detected Electron/Chromium runtime backing this adapter.
   */
  runtimeAwareness(): AutomationBrowserRuntime {
    return this.runtimeContext;
  }

  // ============================================================================
  // ChatCapabilities (abstract - must be implemented by subclasses)
  // ============================================================================

  /** Service identifier (e.g., 'chatgpt', 'claude', 'gemini', 'grok') */
  abstract readonly serviceId: string;

  /** Human-readable service name */
  abstract readonly displayName: string;

  /** Primary URL for this service */
  abstract readonly primaryUrl: string;

  /**
   * Check if a specific feature is supported.
   *
   * @param feature - The feature to check
   * @returns True if the feature is supported
   */
  abstract supports(feature: ChatFeature): boolean;

  /**
   * Get all supported features.
   *
   * @returns Set of supported features
   */
  abstract supportedFeatures(): Set<ChatFeature>;

  /**
   * Get available models (if ModelSelection is supported).
   *
   * @returns Array of available models
   */
  abstract availableModels(): ModelInfo[];

  /**
   * Get current subscription tier limitations.
   * Default implementation returns null.
   *
   * @returns Tier information or null
   */
  tierInfo(): TierInfo | null {
    return null;
  }

  // ============================================================================
  // Authentication
  // ============================================================================

  /**
   * Verify login status for this service.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param options - `readOnly`: answer no gate (types.ts `VerifyLoginOptions`)
   * @returns Login status information
   */
  abstract verifyLogin(frame: Frame, options?: VerifyLoginOptions): Promise<LoginStatus>;

  /**
   * Collect provider usage-limit telemetry from the authenticated browser page.
   *
   * Default implementation is explicit so unsupported providers fail closed.
   *
   * @param _frame - The Playwright Frame containing the provider UI
   * @returns Provider usage telemetry
   */
  async getUsageInfo(_frame: Frame): Promise<UsageRecord> {
    throw ChatError.notImplemented('getUsageInfo');
  }

  // ============================================================================
  // Selectors (abstract - must be implemented by subclasses)
  // ============================================================================

  abstract inputSelector(): Selector;
  abstract submitSelector(): Selector;
  abstract stopSelector(): Selector | null;
  abstract responseContainerSelector(): Selector;
  abstract messageSelector(role: MessageRole): Selector;
  abstract streamingIndicatorSelector(): Selector | null;
  abstract sidebarSelector(): Selector;
  abstract chatItemSelector(): Selector;
  abstract newChatSelector(): Selector;

  // ============================================================================
  // ChatInterface implementation
  // ============================================================================

  /**
   * Submit a prompt and receive streaming events.
   * Must be implemented by subclasses for service-specific streaming.
   */
  abstract submitPrompt(
    frame: Frame,
    prompt: string,
    options?: SubmitOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown>;

  /**
   * Submit a prompt and wait for complete response (non-streaming).
   * Default implementation collects all stream events into a ChatResponse.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @param prompt - The text prompt to submit
   * @param options - Optional submit options
   * @returns The complete response
   */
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

  /**
   * Collect stream events into a ChatResponse.
   * Aggregates text deltas, thinking content, artifacts, and citations.
   *
   * @param events - Array of stream events to collect
   * @returns Aggregated ChatResponse
   */
  protected collectResponse(events: ChatStreamEvent[]): ChatResponse {
    let content = '';
    let thinkingContent = '';
    let messageId: string | undefined;
    let model: string | undefined;
    let usage: TokenUsage | undefined;
    let durationMs: number | undefined;
    const artifacts: ArtifactInfo[] = [];
    const artifactContents: Map<string, string> = new Map();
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

        case 'artifact_start':
          artifacts.push({
            id: event.artifactId,
            artifactType: event.artifactType,
            title: event.title,
            content: '',
          });
          artifactContents.set(event.artifactId, '');
          break;

        case 'artifact_delta':
          {
            const current = artifactContents.get(event.artifactId) ?? '';
            artifactContents.set(event.artifactId, current + event.content);
          }
          break;

        case 'artifact_end':
          {
            const artifact = artifacts.find(a => a.id === event.artifactId);
            if (artifact) {
              artifact.content = artifactContents.get(event.artifactId);
            }
          }
          break;

        case 'citation':
          citations.push({
            index: event.index,
            url: event.url,
            title: event.title,
            snippet: event.snippet,
          });
          break;

        // Other events don't contribute to the final response
        default:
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

  /**
   * Check if a response is currently being generated.
   * Must be implemented by subclasses.
   */
  abstract isStreaming(frame: Frame): Promise<boolean>;

  /**
   * Stop the current generation.
   * Must be implemented by subclasses.
   */
  abstract stopGeneration(frame: Frame): Promise<void>;

  /**
   * Get all messages visible in the current chat.
   * Must be implemented by subclasses.
   */
  abstract enumerateMessages(frame: Frame): Promise<ChatMessage[]>;

  /**
   * Get the most recent assistant message.
   * Default implementation uses enumerateMessages.
   *
   * @param frame - The Playwright Frame containing the chat UI
   * @returns The last assistant message, or null if none
   */
  async lastResponse(frame: Frame): Promise<ChatMessage | null> {
    const messages = await this.enumerateMessages(frame);
    for (let i = messages.length - 1; i >= 0; i--) {
      if (messages[i].role === MessageRole.Assistant) {
        return messages[i];
      }
    }
    return null;
  }

  /**
   * Select a specific model.
   * Default implementation throws NotImplemented.
   * Override in subclasses that support model selection.
   */
  async selectModel(_frame: Frame, _modelId: string): Promise<void> {
    if (!this.supports('model_selection' as ChatFeature)) {
      throw ChatError.featureNotSupported('model_selection' as ChatFeature);
    }
    throw ChatError.notImplemented('selectModel');
  }

  /**
   * Get the currently selected model.
   * Default implementation returns null.
   * Override in subclasses that support model selection.
   */
  async currentModel(_frame: Frame): Promise<string | null> {
    return null;
  }

  /**
   * Identify the account the page is signed in to: its e-mail and the
   * service's own subscription-plan name, read from the service's session
   * endpoint (never from the profile's name, which can drift from the account
   * actually signed in). Recorded per profile by the capability cache.
   * Default: unknown (null). Must not throw.
   */
  async detectAccount(_frame: Frame): Promise<{ email?: string; plan?: string } | null> {
    return null;
  }

  /**
   * Enable or disable web search for the next prompt.
   * Default implementation throws NotImplemented.
   * Override in subclasses that support web search.
   */
  async setWebSearch(_frame: Frame, _enabled: boolean): Promise<void> {
    if (!this.supports('web_search' as ChatFeature)) {
      throw ChatError.featureNotSupported('web_search' as ChatFeature);
    }
    throw ChatError.notImplemented('setWebSearch');
  }

  /**
   * Enable or disable extended thinking for the next prompt.
   * Default implementation throws NotImplemented.
   * Override in subclasses that support extended thinking.
   */
  async setExtendedThinking(_frame: Frame, _enabled: boolean, _budget?: number): Promise<void> {
    if (!this.supports('extended_thinking' as ChatFeature)) {
      throw ChatError.featureNotSupported('extended_thinking' as ChatFeature);
    }
    throw ChatError.notImplemented('setExtendedThinking');
  }

  /**
   * Start a deep research session.
   * Default implementation throws NotImplemented.
   * Override in subclasses that support deep research.
   */
  async *startDeepResearch(
    _frame: Frame,
    _query: string,
    _options?: DeepResearchOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    // Preserve deferred async-generator error semantics without emitting an event.
    yield* [];
    if (!this.supports('deep_research' as ChatFeature)) {
      throw ChatError.featureNotSupported('deep_research' as ChatFeature);
    }
    throw ChatError.notImplemented('startDeepResearch');
  }

  // ============================================================================
  // ChatHistoryProvider implementation
  // ============================================================================

  /**
   * List available chat sessions from the sidebar.
   * Must be implemented by subclasses.
   */
  abstract listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]>;

  /**
   * Load a specific chat by ID.
   * Must be implemented by subclasses.
   */
  abstract loadChat(frame: Frame, chatId: string): Promise<ChatSession>;

  /**
   * Create a new chat session.
   * Must be implemented by subclasses.
   */
  abstract newChat(frame: Frame): Promise<ChatSession>;

  /**
   * Delete a chat.
   * Default implementation throws NotImplemented.
   * Override in subclasses to implement deletion.
   */
  async deleteChat(_frame: Frame, _chatId: string): Promise<void> {
    throw ChatError.notImplemented('deleteChat');
  }

  /**
   * Rename a chat.
   * Default implementation throws NotImplemented.
   * Override in subclasses to implement renaming.
   */
  async renameChat(_frame: Frame, _chatId: string, _newTitle: string): Promise<void> {
    throw ChatError.notImplemented('renameChat');
  }

  /**
   * Export a chat (if ChatExport is supported).
   * Default implementation throws NotImplemented or FeatureNotSupported.
   */
  async exportChat(_frame: Frame, _chatId: string, _format: ExportFormat): Promise<ExportedChat> {
    if (!this.supports('chat_export' as ChatFeature)) {
      throw ChatError.featureNotSupported('chat_export' as ChatFeature);
    }
    throw ChatError.notImplemented('exportChat');
  }

  /**
   * Share a chat (if ChatSharing is supported).
   * Default implementation throws NotImplemented or FeatureNotSupported.
   */
  async shareChat(_frame: Frame, _chatId: string, _options?: ShareOptions): Promise<ShareResult> {
    if (!this.supports('chat_sharing' as ChatFeature)) {
      throw ChatError.featureNotSupported('chat_sharing' as ChatFeature);
    }
    throw ChatError.notImplemented('shareChat');
  }

  // ============================================================================
  // Utility Methods
  // ============================================================================

  /**
   * Navigate to this service's primary URL and wait for load.
   *
   * @param frame - The Playwright Frame to navigate
   */
  async navigateToService(frame: Frame): Promise<void> {
    await frame.goto(this.primaryUrl, { waitUntil: 'domcontentloaded' });
  }

  // ============================================================================
  // Conversation continuation (multi-turn across CLI invocations)
  // ============================================================================

  /**
   * URL path segment that precedes a conversation id for this service
   * (e.g. ChatGPT `/c/{id}` → `'c'`, Gemini `/app/{id}` → `'app'`). Adapters
   * that expose per-conversation URLs override this; the base returns `null`,
   * meaning conversations are not URL-addressable and continue-by-id is
   * unsupported.
   */
  protected conversationUrlSegment(): string | null {
    return null;
  }

  /**
   * Parse the service-assigned conversation id out of a page URL.
   *
   * Returns `undefined` for a fresh/unsaved chat (the service only mints an id
   * once the first message is sent), so callers should read this AFTER a
   * successful submit to learn the id to reuse for a follow-up turn.
   *
   * @param url - A page URL (typically `frame.url()`).
   */
  conversationIdFromUrl(url: string): string | undefined {
    const seg = this.conversationUrlSegment();
    if (!seg) {
      return undefined;
    }
    const match = url.match(new RegExp(`/${seg}/([^/?#]+)`));
    return match ? match[1] : undefined;
  }

  /**
   * Build the absolute URL that opens an existing conversation by id.
   *
   * @param conversationId - A service conversation id previously returned by
   *   {@link conversationIdFromUrl}.
   * @throws ChatError NotImplemented when the service has no URL-addressable
   *   conversations.
   */
  conversationUrl(conversationId: string): string {
    const seg = this.conversationUrlSegment();
    if (!seg) {
      throw ChatError.notImplemented('conversationUrl');
    }
    const origin = new URL(this.primaryUrl).origin;
    return `${origin}/${seg}/${conversationId}`;
  }

  /**
   * Navigate to and open the most recent conversation from the sidebar.
   *
   * Used by `--continue-session` when no explicit id is given: pick the top
   * (most-recently-active) thread and continue it. Returns the conversation id
   * that was opened, or `undefined` when there is no prior conversation.
   *
   * @param frame - The Playwright Frame to navigate.
   */
  async openMostRecentConversation(frame: Frame): Promise<string | undefined> {
    // The sidebar renders asynchronously after auth, so listing immediately
    // races an empty DOM and would wrongly report "no prior conversation".
    // Wait for at least one chat item to attach (bounded) before listing.
    try {
      const chatItem = this.chatItemSelector() as SelectorBuilder;
      await chatItem.waitOn(frame, { timeout: 15000 });
    } catch {
      // No chat items appeared within the deadline — treat as no history.
      return undefined;
    }
    const chats = await this.listChats(frame, { limit: 1 });
    const id = chats[0]?.id;
    if (!id) {
      return undefined;
    }
    await frame.goto(this.conversationUrl(id), { waitUntil: 'domcontentloaded' });
    return id;
  }

  // ============================================================================
  // Thread enumeration & extraction (`ah threads list` / `ah threads get`)
  // ============================================================================

  /**
   * Reveal the history sidebar when the service keeps it collapsed by default.
   *
   * Some services (e.g. Gemini) render the recent-conversation list only after
   * the left "side panel" is expanded; scraping without expanding it yields an
   * empty list. The base implementation is a no-op (services whose sidebar is
   * always present — like ChatGPT at desktop widths — need nothing here);
   * override to click the menu/hamburger control.
   *
   * @param _frame - The Playwright Frame containing the chat UI.
   */
  protected async revealHistorySidebar(_frame: Frame): Promise<void> {
    // Default: nothing to do.
  }

  /**
   * Enumerate the existing conversation threads from the history sidebar.
   *
   * Backs `ah threads list`: opens/expands the sidebar, then returns the
   * threads with their service id (parsed from the `/c/{id}` or `/app/{id}`
   * URL), title, and last-updated timestamp when the UI exposes one. The base
   * implementation reveals the sidebar (if the service overrides
   * {@link revealHistorySidebar}) and delegates to {@link listChats}; adapters
   * with a non-anchor sidebar override this with a DOM scraper.
   *
   * @param frame - The Playwright Frame containing the chat UI.
   * @param options - Optional listing options (e.g. `limit`).
   */
  async listThreads(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    await this.revealHistorySidebar(frame).catch(() => undefined);
    // Give the async-rendered sidebar a chance to populate before scraping.
    try {
      const chatItem = this.chatItemSelector() as SelectorBuilder;
      await chatItem.waitOn(frame, { timeout: 15000 });
    } catch {
      // Fall through: listChats may still find items via a fallback selector,
      // and an empty result is a legitimate "no history" answer.
    }
    return this.listChats(frame, options);
  }

  /**
   * Navigate the frame so that conversation `conversationId` is loaded and
   * ready to extract. The base implementation does a direct URL navigation to
   * {@link conversationUrl}; adapters whose SPA renders a zero-state on a
   * cold direct-URL load (e.g. Gemini) override this to route through the app
   * shell (open home → reveal sidebar → click the thread) instead.
   *
   * @param frame - The Playwright Frame to navigate.
   * @param conversationId - The service conversation id to open.
   */
  async openConversation(frame: Frame, conversationId: string): Promise<void> {
    await frame.goto(this.conversationUrl(conversationId), { waitUntil: 'domcontentloaded' });
  }

  /**
   * Extract the full conversation currently loaded in the frame as Markdown.
   *
   * Backs `ah threads get`: after navigating to a conversation URL, render every
   * turn (user + assistant) into a single Markdown document. The base
   * implementation formats {@link enumerateMessages}; adapters whose message DOM
   * is not covered by `enumerateMessages` (e.g. Gemini's `<user-query>` /
   * `<model-response>` custom elements) override this.
   *
   * @param frame - The Playwright Frame containing the loaded conversation.
   */
  async extractConversationMarkdown(frame: Frame): Promise<string> {
    const messages = await this.enumerateMessages(frame);
    return this.formatConversationTurns(
      messages.map(m => ({
        role:
          m.role === MessageRole.User
            ? 'user'
            : m.role === MessageRole.Assistant
              ? 'assistant'
              : 'system',
        content: m.content,
      })),
    );
  }

  /**
   * Render conversation turns as a single Markdown document with a
   * `## User`/`## Assistant`/`## System` heading per turn. Shared by the base
   * {@link extractConversationMarkdown} and provider overrides whose message DOM
   * requires a custom in-page walk (e.g. Gemini) — those return
   * {@link ConversationTurn}s and format them here rather than re-implementing
   * the heading/whitespace rules. Empty turns are dropped.
   *
   * @param turns - Normalized conversation turns in document order.
   */
  protected formatConversationTurns(turns: ConversationTurn[]): string {
    return turns
      .filter(t => t.content.trim().length > 0)
      .map(t => {
        const who = t.role === 'user' ? 'User' : t.role === 'assistant' ? 'Assistant' : 'System';
        return `## ${who}\n\n${t.content.trim()}`;
      })
      .join('\n\n');
  }

  /**
   * Normalize raw scraped thread/chat rows into {@link ChatSummary} objects:
   * drop rows without an id, dedup by id (first occurrence wins), then apply the
   * `limit` option. Shared tail for {@link listChatsFromSidebar} and the
   * `listThreads` overrides so the dedup + limit logic lives in one place.
   *
   * @param raw - Raw rows produced by a provider scraper.
   * @param options - Optional listing options (`limit`).
   */
  protected finalizeThreadSummaries(
    raw: RawThreadSummary[],
    options?: ListChatsOptions,
  ): ChatSummary[] {
    const seen = new Set<string>();
    const chats: ChatSummary[] = [];
    for (const item of raw) {
      if (!item.id || seen.has(item.id)) {
        continue;
      }
      seen.add(item.id);
      chats.push({ id: item.id, title: item.title, url: item.url });
    }
    if (options?.limit !== undefined && options.limit >= 0) {
      return chats.slice(0, options.limit);
    }
    return chats;
  }

  /**
   * List chats by scraping the sidebar's conversation anchors. Finds every
   * {@link chatItemSelector} element, reads its `href`, extracts the service
   * conversation id via {@link conversationIdFromUrl} (which keys off the
   * adapter's own {@link conversationUrlSegment}), and normalizes the rows with
   * {@link finalizeThreadSummaries}. Providers whose sidebar renders plain
   * `<a href="…">` rows use this verbatim; those with a non-anchor sidebar
   * (e.g. Gemini's custom `listThreads`) scrape differently.
   *
   * @param frame - The Playwright Frame containing the chat UI.
   * @param options - Optional listing options (`limit`).
   */
  protected async listChatsFromSidebar(
    frame: Frame,
    options?: ListChatsOptions,
  ): Promise<ChatSummary[]> {
    const chatItemSelectorObj = this.chatItemSelector() as SelectorBuilder;
    const chatElements = await chatItemSelectorObj.findAllOn(frame);

    const raw: RawThreadSummary[] = [];
    for (const element of chatElements) {
      const href = await element.getAttribute('href');
      const id = href ? this.conversationIdFromUrl(href) : undefined;
      if (!id) {
        continue;
      }
      const title = await element.textContent();
      raw.push({ id, title: title?.trim() || undefined, url: href ?? undefined });
    }

    return this.finalizeThreadSummaries(raw, options);
  }

  /**
   * Type text into the input field.
   * Handles both regular inputs and contenteditable divs.
   *
   * @param frame - The Playwright Frame containing the input
   * @param text - Text to type
   */
  /**
   * Character count above which we insert the message via a synthetic inline
   * paste instead of Playwright's char-by-char `type()`. `type()` dispatches one
   * keystroke round-trip per character; a multi-KB prompt (e.g. a ~4 KB
   * remediation ask) needs thousands of round-trips and cannot finish within the
   * default 30 s timeout when the host is under load, throwing
   * `elementHandle.type: Timeout 30000ms exceeded`. Below this threshold we keep
   * the faithful keystroke path (some composers only wire up autosize/send-enable
   * on real key events).
   */
  private static readonly INLINE_PASTE_THRESHOLD = 500;

  protected async typeIntoInput(frame: Frame, text: string): Promise<void> {
    const selectorObj = this.inputSelector();
    // Cast to SelectorBuilder to access waitOn method
    const builder = selectorObj as SelectorBuilder;
    const input = await builder.waitOn(frame);

    // Check if it's contenteditable
    const isContentEditable = await input.evaluate(el =>
      (el as Element).getAttribute('contenteditable'),
    );

    if (isContentEditable === 'true') {
      // For contenteditable composers (ChatGPT / Gemini rich editors).
      await input.focus();

      if (text.length > ChatServiceAdapter.INLINE_PASTE_THRESHOLD) {
        // Long inline message: dispatch a synthetic `paste` ClipboardEvent
        // carrying text/plain into the focused composer. This inserts the whole
        // buffer in one shot (no per-character round-trips) while still firing
        // the input/paste events the editor listens on to sync its model and
        // enable the send button. This is the INLINE analogue of ChatGPT's
        // attachment paste — no file chip, the text lands directly in the box.
        const inserted = await input
          .evaluate((el, payload) => {
            const dt = new DataTransfer();
            dt.setData('text/plain', payload);
            const evt = new ClipboardEvent('paste', {
              clipboardData: dt,
              bubbles: true,
              cancelable: true,
            });
            el.dispatchEvent(evt);
            // Some editors don't act on a dispatched paste (they read the OS
            // clipboard). Detect that by checking whether any text landed; if
            // not, fall back to execCommand insertText which most rich editors
            // honor for programmatic insertion.
            const asEl = el as HTMLElement;
            const landed = (asEl.textContent ?? '').includes(payload.slice(0, 32));
            if (!landed) {
              asEl.focus();
              document.execCommand?.('insertText', false, payload);
            }
            const after = asEl.textContent ?? '';
            return after.includes(payload.slice(0, 32));
          }, text)
          .catch(() => false);

        if (!inserted) {
          // Last resort: char-by-char type with a length-scaled timeout so the
          // keystroke round-trips have enough head-room under load (~60ms/char,
          // floor of 60s) rather than the default 30s that a big prompt busts.
          await input.type(text, { timeout: Math.max(60_000, text.length * 60) });
        }
      } else {
        // Short instruction: faithful keystroke path, but still give it a
        // length-scaled timeout to be safe under load.
        await input.type(text, { timeout: Math.max(60_000, text.length * 60) });
      }
    } else {
      // For regular inputs, use fill (already single-shot, no per-char timeout).
      await input.fill(text);
    }
  }

  /**
   * Click the submit button.
   *
   * @param frame - The Playwright Frame containing the button
   */
  protected async clickSubmit(frame: Frame): Promise<void> {
    const selectorObj = this.submitSelector();
    // Cast to SelectorBuilder to access waitOn method
    const builder = selectorObj as SelectorBuilder;
    const button = await builder.waitOn(frame);
    await button.click();
  }

  /**
   * Wait for streaming to complete.
   * Polls isStreaming until it returns false or timeout is reached.
   *
   * @param frame - The Playwright Frame to check
   * @param timeoutMs - Timeout in milliseconds (default: 120000)
   */
  protected async waitForStreamingComplete(
    frame: Frame,
    timeoutMs: number = 120000,
  ): Promise<void> {
    const startTime = Date.now();

    while (Date.now() - startTime < timeoutMs) {
      const streaming = await this.isStreaming(frame);
      if (!streaming) return;
      await new Promise(resolve => setTimeout(resolve, 200));
    }

    throw ChatError.timeout('streaming completion', timeoutMs);
  }

  /**
   * Extract text content from an element, handling various content types.
   * Useful for extracting message content from different service UIs.
   *
   * @param frame - The Playwright Frame
   * @param selector - CSS selector for the element
   * @returns Text content of the element
   */
  protected async extractTextContent(frame: Frame, selector: string): Promise<string> {
    const element = await frame.$(selector);
    if (!element) {
      return '';
    }
    const text = await element.textContent();
    return text?.trim() ?? '';
  }

  /**
   * Wait for a selector to be visible.
   *
   * @param frame - The Playwright Frame
   * @param selector - CSS selector to wait for
   * @param timeoutMs - Timeout in milliseconds
   */
  protected async waitForSelector(
    frame: Frame,
    selector: string,
    timeoutMs: number = 10000,
  ): Promise<void> {
    await frame.waitForSelector(selector, { state: 'visible', timeout: timeoutMs });
  }

  /**
   * Check if an element exists and is visible.
   *
   * @param frame - The Playwright Frame
   * @param selector - CSS selector to check
   * @returns True if the element exists and is visible
   */
  protected async isVisible(frame: Frame, selector: string): Promise<boolean> {
    const element = await frame.$(selector);
    if (!element) return false;
    return element.isVisible();
  }
}

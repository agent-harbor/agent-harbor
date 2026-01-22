/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Google Gemini adapter for browser automation.
 * Implements the ChatServiceAdapter interface for the Gemini web interface.
 *
 * Supported features:
 * - Login verification (Google Account)
 * - Quality mode selection (Fast/Quality/Creative)
 * - Web search integration
 * - Code execution sandbox
 * - Image generation
 * - File upload
 * - Voice input
 * - Chat history management
 * - Chat sharing
 *
 * Advanced features (requires Advanced subscription):
 * - Extended thinking (Deep Think mode)
 * - Deep Research with multi-step plan
 * - Canvas collaboration
 * - Google Workspace integration
 *
 * Key differences from ChatGPT/Claude:
 * - Input is contenteditable with aria-label
 * - Quality modes instead of model selection
 * - Deep Research with visible plan steps
 * - Gems for custom personas
 * - URL structure: /app for main, /app/{id} for conversations
 *
 * @see Gemini.status.md for the full design specification and milestones
 */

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
  type DeepResearchOptions,
} from '../types.js';
import {
  geminiSelectors,
  geminiAuthSelectors,
  geminiHistorySelectors,
  geminiModeSelectors,
  geminiResearchSelectors,
  geminiGemsSelectors,
  geminiWorkspaceSelectors,
} from './selectors.js';
import { ChatError } from '../errors.js';

/**
 * Gemini quality mode type.
 * Represents the three quality levels available in Gemini.
 */
export type GeminiMode = 'fast' | 'quality' | 'creative';

/**
 * Google Workspace service type.
 * Services that can be integrated with Gemini.
 */
export type GoogleService = 'gmail' | 'drive' | 'calendar' | 'docs';

/**
 * Information about a Gem (custom persona/assistant).
 */
export interface GemInfo {
  /** Unique identifier for the Gem */
  id: string;
  /** Name of the Gem */
  name: string;
  /** Optional description of the Gem */
  description?: string;
}

/**
 * Options for extended Deep Research sessions.
 */
export interface GeminiResearchOptions extends DeepResearchOptions {
  /** Run research in background mode */
  background?: boolean;
}

/**
 * Gemini-specific service interface extending the base adapter.
 * Provides methods for quality modes, Gems, Deep Research, and Workspace integration.
 */
export interface GeminiService {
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

  /** Connect Google Workspace services */
  connectWorkspace(frame: Frame, services: GoogleService[]): Promise<void>;

  /** Set quality mode (Fast, Quality, Creative) */
  setQualityMode(frame: Frame, mode: GeminiMode): Promise<void>;

  /** Get current quality mode */
  getQualityMode(frame: Frame): Promise<GeminiMode | null>;
}

/**
 * Google Gemini adapter for browser automation.
 * Extends ChatServiceAdapter to provide Gemini-specific functionality.
 *
 * This adapter automates the Gemini web interface at https://gemini.google.com
 * for prompt submission, response streaming, and conversation management.
 */
export class GeminiAdapter extends ChatServiceAdapter implements GeminiService {
  /** Unique service identifier */
  readonly serviceId = 'gemini';

  /** Human-readable service name */
  readonly displayName = 'Google Gemini';

  /** Primary URL for the Gemini web interface */
  readonly primaryUrl = 'https://gemini.google.com/app';

  /**
   * Features supported by Gemini on free tier.
   * Additional features (ExtendedThinking, DeepResearch, Canvas, ExternalIntegrations)
   * are available on Advanced tier and detected dynamically.
   */
  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.WebSearch,
    ChatFeature.CodeExecution,
    ChatFeature.ImageGeneration,
    ChatFeature.FileUpload,
    ChatFeature.VoiceInput,
    ChatFeature.ModelSelection, // Via quality modes
    ChatFeature.ChatHistory,
    ChatFeature.ChatSharing,
  ]);

  /**
   * Check if a specific feature is supported.
   *
   * @param feature - The feature to check
   * @returns True if the feature is supported
   */
  supports(feature: ChatFeature): boolean {
    return GeminiAdapter.SUPPORTED_FEATURES.has(feature);
  }

  /**
   * Get all supported features.
   *
   * @returns Set of supported features
   */
  supportedFeatures(): Set<ChatFeature> {
    return new Set(GeminiAdapter.SUPPORTED_FEATURES);
  }

  /**
   * Get available models (quality modes) on Gemini.
   * Gemini uses quality modes instead of distinct models.
   *
   * @returns Array of available quality modes as ModelInfo
   */
  availableModels(): ModelInfo[] {
    return [
      {
        id: 'fast',
        displayName: 'Fast',
        description: 'Quick responses, lower quality',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'quality',
        displayName: 'Quality',
        description: 'Balanced speed and quality',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'creative',
        displayName: 'Creative',
        description: 'More elaborate responses',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
    ];
  }

  // ============================================================================
  // Selectors
  // ============================================================================

  inputSelector(): Selector {
    return geminiSelectors.input;
  }

  submitSelector(): Selector {
    return geminiSelectors.submit;
  }

  stopSelector(): Selector | null {
    return geminiSelectors.stop;
  }

  responseContainerSelector(): Selector {
    return geminiSelectors.responseContainer;
  }

  messageSelector(role: MessageRole): Selector {
    switch (role) {
      case MessageRole.User:
        return geminiSelectors.userMessage;
      case MessageRole.Assistant:
        return geminiSelectors.assistantMessage;
      case MessageRole.System:
        return geminiSelectors.systemMessage;
    }
  }

  streamingIndicatorSelector(): Selector | null {
    return geminiSelectors.streamingIndicator;
  }

  sidebarSelector(): Selector {
    return geminiHistorySelectors.sidebar;
  }

  chatItemSelector(): Selector {
    return geminiHistorySelectors.chatItem;
  }

  newChatSelector(): Selector {
    return geminiHistorySelectors.newChat;
  }

  // ============================================================================
  // Authentication (M-Gemini-0)
  // ============================================================================

  /**
   * Verify the login status for Gemini.
   * Checks for Google Account indicators (avatar, account button) or
   * logged-out indicators (sign-in links, login button).
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns Login status indicating authenticated, not_authenticated, or unknown
   */
  async verifyLogin(frame: Frame): Promise<LoginStatus> {
    // Check for logged-in indicators (Google Account)
    for (const selector of geminiAuthSelectors.loggedIn) {
      try {
        const element = await frame.$(selector);
        if (element) {
          // Try to extract username/email from the account area
          const username = await this.extractUsername(frame);
          return { status: 'authenticated', username };
        }
      } catch {
        // Selector might fail, continue checking
        continue;
      }
    }

    // Check for logged-out indicators
    for (const selector of geminiAuthSelectors.loggedOut) {
      try {
        const element = await frame.$(selector);
        if (element) {
          return { status: 'not_authenticated' };
        }
      } catch {
        // Selector might fail, continue checking
        continue;
      }
    }

    // Neither logged-in nor logged-out indicators found
    return { status: 'unknown' };
  }

  /**
   * Attempt to extract the username from the Google Account area.
   * This is a best-effort operation; returns undefined if username cannot be found.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns The username/email if found, undefined otherwise
   */
  private async extractUsername(frame: Frame): Promise<string | undefined> {
    try {
      // Try to find username in Google Account button or avatar area
      const accountButton = await frame.$('button[aria-label*="Google Account"]');
      if (accountButton) {
        const label = await accountButton.getAttribute('aria-label');
        if (label) {
          // Extract name from patterns like "Google Account: John Doe"
          const match = label.match(/Google Account[:\s]+(.+)/i);
          if (match) {
            return match[1].trim();
          }
        }
      }

      // Try data-ogsr-up attribute which may contain account info
      const accountEl = await frame.$('[data-ogsr-up]');
      if (accountEl) {
        const text = await accountEl.textContent();
        if (text && text.trim()) {
          return text.trim();
        }
      }
    } catch {
      // Username extraction failed, return undefined
    }

    return undefined;
  }

  // ============================================================================
  // Chat Interface
  // ============================================================================

  /**
   * Default polling interval for streaming observation (ms).
   */
  private static readonly STREAMING_POLL_INTERVAL_MS = 50;

  /**
   * Submit a prompt and receive streaming events.
   *
   * This method:
   * 1. Types the prompt into the input field (contenteditable)
   * 2. Clicks the send button
   * 3. Yields a 'started' event
   * 4. Sets up MutationObserver on the response container
   * 5. While streaming:
   *    - Yields 'text_delta' for each DOM mutation that adds text
   * 6. Yields 'completed' when stop button disappears
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param prompt - The text prompt to submit
   * @param options - Optional submit options (timeout, features)
   * @yields ChatStreamEvent objects as the response streams
   */
  async *submitPrompt(
    frame: Frame,
    prompt: string,
    options?: SubmitOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    const startTime = Date.now();
    const timeout = options?.timeout ?? 120000;

    // Generate a unique observer ID for this streaming session
    const observerId = `gemini_observer_${Date.now()}_${Math.random().toString(36).substring(2, 9)}`;

    // Step 1: Type the prompt into the input field (contenteditable)
    await this.typeIntoInput(frame, prompt);

    // Step 2: Click the send button
    await this.clickSubmit(frame);

    // Step 3: Yield 'started' event
    const startedEvent: ChatStreamEvent = {
      event: 'started',
      timestamp: new Date(),
    };
    yield startedEvent;

    // Step 4: Set up MutationObserver on the response container
    const containerSelector =
      '[data-testid="response-container"], #messages, .conversation-main, [role="presentation"]';

    await this.setupStreamingObserver(frame, containerSelector, observerId);

    // Step 5: Poll for streaming events and yield text_delta events
    let lastContent = '';

    while (Date.now() - startTime < timeout) {
      // Check if streaming has completed (stop button is gone)
      const isCurrentlyStreaming = await this.isStreaming(frame);

      // Poll for new text from the MutationObserver
      const pollResult = await this.pollStreamingObserver(frame, observerId);

      // Process text content
      for (const text of pollResult.text) {
        if (text && text !== lastContent) {
          let delta = text;
          if (text.startsWith(lastContent)) {
            delta = text.substring(lastContent.length);
          }

          if (delta.trim() || delta.includes(' ')) {
            const textDeltaEvent: ChatStreamEvent = {
              event: 'text_delta',
              content: delta,
            };
            yield textDeltaEvent;
          }

          lastContent = text;
        }
      }

      // If streaming has stopped, do one final poll and exit
      if (!isCurrentlyStreaming) {
        const finalPoll = await this.pollStreamingObserver(frame, observerId);
        for (const text of finalPoll.text) {
          if (text && text !== lastContent) {
            let delta = text;
            if (text.startsWith(lastContent)) {
              delta = text.substring(lastContent.length);
            }
            if (delta.trim() || delta.includes(' ')) {
              const textDeltaEvent: ChatStreamEvent = {
                event: 'text_delta',
                content: delta,
              };
              yield textDeltaEvent;
            }
            lastContent = text;
          }
        }
        break;
      }

      // Wait before next poll
      await new Promise(resolve => setTimeout(resolve, GeminiAdapter.STREAMING_POLL_INTERVAL_MS));
    }

    // Clean up the observer
    await this.cleanupStreamingObserver(frame, observerId);

    // Calculate duration
    const durationMs = Date.now() - startTime;

    // Step 6: Yield 'completed' event
    const completedEvent: ChatStreamEvent = {
      event: 'completed',
      durationMs,
    };
    yield completedEvent;
  }

  /**
   * Set up a MutationObserver in the page to capture streaming text changes.
   *
   * @param frame - The Playwright Frame to inject the observer into
   * @param containerSelector - CSS selector for the response container
   * @param observerId - Unique identifier for this observer instance
   */
  private async setupStreamingObserver(
    frame: Frame,
    containerSelector: string,
    observerId: string,
  ): Promise<void> {
    await frame.evaluate(
      ({ selector, id }) => {
        type ObserverStore = Record<string, unknown>;
        const win = window as unknown as { __geminiObserverStore?: ObserverStore };
        if (!win.__geminiObserverStore) {
          win.__geminiObserverStore = {};
        }
        const store = win.__geminiObserverStore;

        // Find the container to observe
        const container = document.querySelector(selector);
        if (!container) {
          store[id] = { text: [], research: [] };
          store[`${id}_stop`] = () => {};
          return;
        }

        // Arrays to collect events
        const events = {
          text: [] as string[],
          research: [] as unknown[],
        };
        store[id] = events;

        // Create the MutationObserver
        const observer = new MutationObserver(mutations => {
          for (const mutation of mutations) {
            if (mutation.type === 'childList') {
              for (const node of mutation.addedNodes) {
                if (node.nodeType === Node.ELEMENT_NODE) {
                  const element = node as Element;

                  // Check for model/assistant message
                  if (element.getAttribute('data-message-role') === 'model') {
                    const text = element.textContent || '';
                    if (text) {
                      events.text.push(text);
                    }
                  }

                  // Check if it contains a model message
                  const modelMsg = element.querySelector?.('[data-message-role="model"]');
                  if (modelMsg) {
                    const text = modelMsg.textContent || '';
                    if (text) {
                      events.text.push(text);
                    }
                  }

                  // Check for research plan steps
                  const researchStep = element.querySelector?.('[data-testid="research-step"]');
                  if (researchStep) {
                    events.research.push({
                      type: 'step',
                      content: researchStep.textContent || '',
                    });
                  }
                }

                // Handle text nodes added directly
                if (node.nodeType === Node.TEXT_NODE) {
                  const text = node.textContent || '';
                  if (text) {
                    events.text.push(text);
                  }
                }
              }
            } else if (mutation.type === 'characterData') {
              const text = mutation.target.textContent || '';
              if (text) {
                events.text.push(text);
              }
            }
          }
        });

        // Observe the container with all relevant mutation types
        observer.observe(container, {
          childList: true,
          subtree: true,
          characterData: true,
        });

        // Store the stop function for cleanup
        store[`${id}_stop`] = () => observer.disconnect();
      },
      { selector: containerSelector, id: observerId },
    );
  }

  /**
   * Poll the streaming observer for new content.
   *
   * @param frame - The Playwright Frame containing the observer
   * @param observerId - Unique identifier for the observer instance
   * @returns Poll result with text and research events
   */
  private async pollStreamingObserver(
    frame: Frame,
    observerId: string,
  ): Promise<{
    text: string[];
    research: Array<{ type: string; content: string }>;
  }> {
    const result = await frame.evaluate(id => {
      type ObserverStore = Record<string, unknown>;
      const win = window as unknown as { __geminiObserverStore?: ObserverStore };
      const store = win.__geminiObserverStore;
      if (!store) {
        return { text: [], research: [] };
      }
      const events = store[id] as { text: string[]; research: unknown[] } | undefined;
      if (!events) {
        return { text: [], research: [] };
      }
      // Copy and clear the arrays
      const result = {
        text: [...events.text],
        research: [...events.research],
      };
      events.text.length = 0;
      events.research.length = 0;
      return result;
    }, observerId);

    return {
      text: result.text,
      research: result.research as Array<{ type: string; content: string }>,
    };
  }

  /**
   * Clean up the streaming observer.
   *
   * @param frame - The Playwright Frame containing the observer
   * @param observerId - Unique identifier for the observer instance
   */
  private async cleanupStreamingObserver(frame: Frame, observerId: string): Promise<void> {
    await frame.evaluate(id => {
      type ObserverStore = Record<string, unknown>;
      const win = window as unknown as { __geminiObserverStore?: ObserverStore };
      const store = win.__geminiObserverStore;
      if (!store) {
        return;
      }
      const stopFn = store[`${id}_stop`] as (() => void) | undefined;
      if (stopFn) {
        stopFn();
      }
      store[id] = undefined;
      store[`${id}_stop`] = undefined;
    }, observerId);
  }

  /**
   * Check if a response is currently being generated.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns True if streaming is in progress (stop button visible)
   */
  async isStreaming(frame: Frame): Promise<boolean> {
    const stopSelectorObj = this.stopSelector();
    if (!stopSelectorObj) {
      return false;
    }

    const builder = stopSelectorObj as SelectorBuilder;
    const stopButton = await builder.findOn(frame);

    if (!stopButton) {
      return false;
    }

    const isVisible = await stopButton.isVisible();
    return isVisible;
  }

  /**
   * Stop the current generation.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   */
  async stopGeneration(frame: Frame): Promise<void> {
    const stopSelectorObj = this.stopSelector();
    if (!stopSelectorObj) {
      return;
    }

    const builder = stopSelectorObj as SelectorBuilder;
    const stopButton = await builder.findOn(frame);

    if (stopButton) {
      const isVisible = await stopButton.isVisible();
      if (isVisible) {
        await stopButton.click();
      }
    }
  }

  /**
   * Get all messages visible in the current chat.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns Array of ChatMessage objects in conversation order
   */
  async enumerateMessages(frame: Frame): Promise<ChatMessage[]> {
    // Find all message elements with data-message-role attribute
    const messageElements = await frame.$$('[data-message-role]');

    const messages: ChatMessage[] = [];

    for (const element of messageElements) {
      const roleAttr = await element.getAttribute('data-message-role');
      if (!roleAttr) {
        continue;
      }

      let role: MessageRole;
      switch (roleAttr) {
        case 'user':
          role = MessageRole.User;
          break;
        case 'model':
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

      messages.push({
        role,
        content,
        id,
      });
    }

    return messages;
  }

  // ============================================================================
  // Chat History (M-Gemini-1, M-Gemini-2, M-Gemini-3)
  // ============================================================================

  /**
   * List available chat sessions from the sidebar.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param options - Optional listing options (limit, etc.)
   * @returns Array of ChatSummary objects representing available chats
   */
  async listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    const chatItemSelectorObj = this.chatItemSelector() as SelectorBuilder;
    const chatElements = await chatItemSelectorObj.findAllOn(frame);

    const chats: ChatSummary[] = [];

    for (const element of chatElements) {
      const href = await element.getAttribute('href');

      // Extract chat ID from href (format: /app/{id})
      let id: string | undefined;
      if (href) {
        const match = href.match(/\/app\/([^/?#]+)/);
        if (match) {
          id = match[1];
        }
      }

      if (!id) {
        continue;
      }

      const title = await element.textContent();
      const url = href ?? undefined;

      chats.push({
        id,
        title: title?.trim() || undefined,
        url,
      });
    }

    // Apply limit if specified
    if (options?.limit !== undefined && options.limit >= 0) {
      return chats.slice(0, options.limit);
    }

    return chats;
  }

  /**
   * Load a specific chat by ID.
   *
   * @param frame - The Playwright Frame to navigate
   * @param chatId - The unique identifier for the chat to load
   * @returns A ChatSession containing the loaded messages
   */
  async loadChat(frame: Frame, chatId: string): Promise<ChatSession> {
    // Gemini uses /app/{id} URL structure
    // Resolve relative to current URL to work with mock server
    const startingUrl = frame.url();
    let chatUrl: string;

    if (startingUrl && startingUrl !== 'about:blank') {
      try {
        const baseUrl = new URL(startingUrl);
        chatUrl = new URL(`/app/${chatId}`, baseUrl.origin).toString();
      } catch {
        // Fall back to relative URL
        chatUrl = `/app/${chatId}`;
      }
    } else {
      // Default to production Gemini URL
      chatUrl = `https://gemini.google.com/app/${chatId}`;
    }

    await frame.goto(chatUrl, { waitUntil: 'domcontentloaded' });

    // Wait for messages to load
    try {
      await frame.waitForSelector('[data-message-role]', {
        state: 'attached',
        timeout: 10000,
      });
    } catch {
      // Chat might be empty
    }

    const messages = await this.enumerateMessages(frame);

    // Extract title from page
    let title: string | null = null;
    try {
      const pageTitle = await frame.title();
      if (pageTitle && !pageTitle.includes('Gemini')) {
        title = pageTitle.replace(' | Gemini', '').trim();
      }
    } catch {
      // Title extraction failed
    }

    const currentUrl = frame.url();

    return new ChatSession(chatId, title, this.serviceId, currentUrl, messages, this, frame);
  }

  /**
   * Create a new chat session.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns A new ChatSession with no messages
   */
  async newChat(frame: Frame): Promise<ChatSession> {
    // Try to click the new chat button or navigate directly
    const newChatSelectorObj = this.newChatSelector() as SelectorBuilder;

    try {
      const newChatButton = await newChatSelectorObj.waitOn(frame, { timeout: 5000 });
      await newChatButton.click();
    } catch {
      // Fallback: navigate directly to /app
      const currentUrl = frame.url();
      let newChatUrl: string;

      if (currentUrl && currentUrl !== 'about:blank') {
        try {
          const baseUrl = new URL(currentUrl);
          newChatUrl = new URL('/app', baseUrl.origin).toString();
        } catch {
          newChatUrl = '/app';
        }
      } else {
        newChatUrl = 'https://gemini.google.com/app';
      }

      await frame.goto(newChatUrl, { waitUntil: 'domcontentloaded' });
    }

    // Wait for navigation/page update
    await frame.page()?.waitForTimeout(500);

    // Wait for input to be ready
    const inputSelectorObj = this.inputSelector() as SelectorBuilder;
    await inputSelectorObj.waitOn(frame, { timeout: 10000 });

    const currentUrl = frame.url();
    const newChatId = `new-chat-${Date.now()}`;

    return new ChatSession(newChatId, null, this.serviceId, currentUrl, [], this, frame);
  }

  // ============================================================================
  // Quality Mode Selection (M-Gemini-6)
  // ============================================================================

  /**
   * Get the currently selected quality mode.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns Quality mode ID or null if unknown
   */
  async getQualityMode(frame: Frame): Promise<GeminiMode | null> {
    const modeButton = await frame.$(geminiModeSelectors.modeButton);
    if (!modeButton) {
      return null;
    }

    const dataMode = await modeButton.getAttribute('data-current-mode');
    if (dataMode && ['fast', 'quality', 'creative'].includes(dataMode)) {
      return dataMode as GeminiMode;
    }

    const textContent = await modeButton.textContent();
    if (!textContent) {
      return null;
    }

    const text = textContent.trim().toLowerCase();

    if (text.includes('fast')) return 'fast';
    if (text.includes('quality')) return 'quality';
    if (text.includes('creative')) return 'creative';

    return null;
  }

  /**
   * Set the quality mode.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param mode - The quality mode to set (fast, quality, creative)
   */
  async setQualityMode(frame: Frame, mode: GeminiMode): Promise<void> {
    const validModes: GeminiMode[] = ['fast', 'quality', 'creative'];
    if (!validModes.includes(mode)) {
      throw new ChatError(
        'ServiceError',
        `Invalid quality mode: ${mode}. Valid modes: ${validModes.join(', ')}`,
        { mode, validModes },
      );
    }

    // Click the mode selector to open dropdown
    const modeButton = await frame.$(geminiModeSelectors.modeButton);
    if (!modeButton) {
      throw ChatError.elementNotFound('Mode selector button', geminiModeSelectors.modeButton);
    }

    await modeButton.click();

    // Wait for and click the mode option
    const modeOptionSelector = `[data-testid="mode-option-${mode}"]`;
    try {
      await frame.waitForSelector(modeOptionSelector, {
        state: 'visible',
        timeout: 5000,
      });
    } catch {
      const page = frame.page();
      if (page) {
        await page.keyboard.press('Escape');
      }
      throw ChatError.elementNotFound(`Mode option for ${mode}`, modeOptionSelector);
    }

    const modeOption = await frame.$(modeOptionSelector);
    if (!modeOption) {
      const page = frame.page();
      if (page) {
        await page.keyboard.press('Escape');
      }
      throw ChatError.elementNotFound(`Mode option for ${mode}`, modeOptionSelector);
    }

    await modeOption.click();

    // Wait for dropdown to close
    try {
      await frame.waitForSelector(modeOptionSelector, {
        state: 'hidden',
        timeout: 5000,
      });
    } catch {
      console.warn('Mode selection dropdown may not have closed properly');
    }
  }

  /**
   * currentModel implementation using quality modes.
   * For Gemini, the "model" is the quality mode.
   */
  async currentModel(frame: Frame): Promise<string | null> {
    return this.getQualityMode(frame);
  }

  /**
   * selectModel implementation using quality modes.
   * For Gemini, selecting a "model" means setting the quality mode.
   */
  async selectModel(frame: Frame, modelId: string): Promise<void> {
    const validModes: GeminiMode[] = ['fast', 'quality', 'creative'];
    if (!validModes.includes(modelId as GeminiMode)) {
      throw new ChatError(
        'ServiceError',
        `Invalid model ID: ${modelId}. Valid models: ${validModes.join(', ')}`,
        { modelId, validModels: validModes },
      );
    }
    await this.setQualityMode(frame, modelId as GeminiMode);
  }

  // ============================================================================
  // Deep Research (M-Gemini-7)
  // ============================================================================

  /**
   * Start a Deep Research session with custom options.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param query - The research query
   * @param options - Optional research configuration
   * @yields ChatStreamEvent objects including research-specific events
   */
  async *startDeepResearchExtended(
    frame: Frame,
    query: string,
    options?: GeminiResearchOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    // Activate Deep Research mode
    const researchToggle = await frame.$(geminiResearchSelectors.toggle);
    if (!researchToggle) {
      throw ChatError.elementNotFound('Deep Research toggle', geminiResearchSelectors.toggle);
    }

    await researchToggle.click();

    // Wait a moment for the mode to activate
    await frame.page()?.waitForTimeout(200);

    const timeout = options?.maxDurationMs ?? 300000; // Default 5 minutes for research

    // Yield a research plan event
    const researchPlanEvent: ChatStreamEvent = {
      event: 'research_plan_created',
      steps: [
        { index: 0, description: 'Initial search', query },
        { index: 1, description: 'Analyzing sources' },
        { index: 2, description: 'Deep analysis' },
        { index: 3, description: 'Synthesizing findings' },
      ],
      estimatedDurationMs: timeout,
    };
    yield researchPlanEvent;

    // Delegate to standard submitPrompt for streaming
    for await (const event of this.submitPrompt(frame, query, { timeout })) {
      yield event;
    }
  }

  /**
   * Start a Deep Research session (standard interface).
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param query - The research query
   * @param options - Optional research options
   * @yields ChatStreamEvent objects as research progresses
   */
  async *startDeepResearch(
    frame: Frame,
    query: string,
    options?: DeepResearchOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    yield* this.startDeepResearchExtended(frame, query, options);
  }

  // ============================================================================
  // Gems (M-Gemini-8)
  // ============================================================================

  /**
   * List available Gems (custom personas).
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns Array of GemInfo objects
   */
  async listGems(frame: Frame): Promise<GemInfo[]> {
    // Click the Gems button to open the panel
    const gemsButton = await frame.$(geminiGemsSelectors.button);
    if (!gemsButton) {
      // Gems might not be available on this account
      return [];
    }

    await gemsButton.click();

    // Wait for the Gems list to appear
    try {
      await frame.waitForSelector(geminiGemsSelectors.list, {
        state: 'visible',
        timeout: 5000,
      });
    } catch {
      return [];
    }

    // Get all Gem items
    const gemItems = await frame.$$(geminiGemsSelectors.item);
    const gems: GemInfo[] = [];

    for (const item of gemItems) {
      const id = await item.getAttribute('data-gem-id');
      const name = await item.textContent();

      if (id && name) {
        gems.push({
          id,
          name: name.trim(),
        });
      }
    }

    // Close the Gems panel
    const page = frame.page();
    if (page) {
      await page.keyboard.press('Escape');
    }

    return gems;
  }

  /**
   * Select a Gem (custom persona).
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param gemId - ID of the Gem to select
   */
  async selectGem(frame: Frame, gemId: string): Promise<void> {
    // Open the Gems panel
    const gemsButton = await frame.$(geminiGemsSelectors.button);
    if (!gemsButton) {
      throw ChatError.elementNotFound('Gems button', geminiGemsSelectors.button);
    }

    await gemsButton.click();

    // Wait for the Gems list
    try {
      await frame.waitForSelector(geminiGemsSelectors.list, {
        state: 'visible',
        timeout: 5000,
      });
    } catch {
      throw ChatError.elementNotFound('Gems list', geminiGemsSelectors.list);
    }

    // Find and click the specific Gem
    const gemSelector = `${geminiGemsSelectors.item}[data-gem-id="${gemId}"]`;
    const gemItem = await frame.$(gemSelector);
    if (!gemItem) {
      const page = frame.page();
      if (page) {
        await page.keyboard.press('Escape');
      }
      throw ChatError.elementNotFound(`Gem with ID ${gemId}`, gemSelector);
    }

    await gemItem.click();
  }

  // ============================================================================
  // Google Workspace Integration (M-Gemini-9)
  // ============================================================================

  /**
   * Connect Google Workspace services.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param services - Array of services to connect (gmail, drive, calendar, docs)
   */
  async connectWorkspace(frame: Frame, services: GoogleService[]): Promise<void> {
    // Open Workspace settings
    const settingsButton = await frame.$(geminiWorkspaceSelectors.settingsButton);
    if (!settingsButton) {
      throw ChatError.elementNotFound(
        'Workspace settings button',
        geminiWorkspaceSelectors.settingsButton,
      );
    }

    await settingsButton.click();

    // Wait for the settings panel
    try {
      await frame.waitForSelector(geminiWorkspaceSelectors.servicesList, {
        state: 'visible',
        timeout: 5000,
      });
    } catch {
      throw ChatError.elementNotFound(
        'Workspace services list',
        geminiWorkspaceSelectors.servicesList,
      );
    }

    // Toggle each requested service
    const serviceToggles: Record<GoogleService, string> = {
      gmail: geminiWorkspaceSelectors.gmailToggle,
      drive: geminiWorkspaceSelectors.driveToggle,
      calendar: geminiWorkspaceSelectors.calendarToggle,
      docs: geminiWorkspaceSelectors.docsToggle,
    };

    for (const service of services) {
      const toggleSelector = serviceToggles[service];
      if (!toggleSelector) {
        console.warn(`Unknown service: ${service}`);
        continue;
      }

      const toggle = await frame.$(toggleSelector);
      if (toggle) {
        // Check if already enabled
        const isEnabled = (await toggle.getAttribute('aria-pressed')) === 'true';
        if (!isEnabled) {
          await toggle.click();
          await frame.page()?.waitForTimeout(100);
        }
      }
    }

    // Close the settings panel
    const page = frame.page();
    if (page) {
      await page.keyboard.press('Escape');
    }
  }
}

// Re-export selectors for direct access
export {
  geminiSelectors,
  geminiAuthSelectors,
  geminiHistorySelectors,
  geminiModeSelectors,
  geminiResearchSelectors,
  geminiGemsSelectors,
  geminiWorkspaceSelectors,
  geminiFeatureSelectors,
} from './selectors.js';

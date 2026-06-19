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
  type UsageRecord,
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
import { getGeminiUsageInfo } from './usage.js';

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
   * Collect Gemini usage-limit telemetry through the authenticated quota fetch.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns Usage telemetry for the current authenticated account
   */
  async getUsageInfo(frame: Frame): Promise<UsageRecord> {
    return getGeminiUsageInfo(frame);
  }

  /**
   * Verify the login status for Gemini.
   * Checks for Google Account indicators (avatar, account button) or
   * logged-out indicators (sign-in links, login button).
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns Login status indicating authenticated, not_authenticated, or unknown
   */
  async verifyLogin(frame: Frame): Promise<LoginStatus> {
    // Check for logged-out indicators FIRST — "Sign in" button is a strong
    // negative signal and avoids false positives from Google infrastructure
    // elements that exist on the page regardless of login state.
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

    // Step 1: Type the prompt into the input field (contenteditable)
    await this.typeIntoInput(frame, prompt);

    // Step 2: Click the send button
    await this.clickSubmit(frame);

    // Step 3: Yield 'started' event
    yield { event: 'started', timestamp: new Date() } as ChatStreamEvent;

    // Step 4: Poll for the response using direct DOM scraping.
    //
    // Gemini's DOM is complex and doesn't reliably expose data-message-role
    // attributes or a stop button that matches our selectors. Instead of a
    // MutationObserver (which captures typing into the contenteditable and
    // produces false positives), we poll extractLastResponseContent() and
    // wait until the response stabilizes (no changes for 2 seconds).
    let lastContent = '';
    let lastChangeTime = Date.now();
    let responseAppeared = false;
    // For deep research, use a much longer stability threshold since the
    // response text may not change for minutes during the research phase.
    const stabilityThresholdMs = options?.deepResearch ? 60000 : 2000;
    const maxWaitForResponseMs = options?.deepResearch ? timeout : Math.min(timeout, 30000);

    while (Date.now() - startTime < timeout) {
      const content = await this.extractLastResponseContent(frame);

      if (content && content !== prompt && !prompt.startsWith(content)) {
        if (content !== lastContent) {
          // New content appeared or existing content grew
          const delta =
            lastContent && content.startsWith(lastContent)
              ? content.substring(lastContent.length)
              : content;

          if (!responseAppeared) {
            // Clear any echoed prompt text — only yield from model response
            responseAppeared = true;
          }

          if (delta.trim()) {
            yield { event: 'text_delta', content: delta } as ChatStreamEvent;
          }

          lastContent = content;
          lastChangeTime = Date.now();
        } else if (responseAppeared && Date.now() - lastChangeTime > stabilityThresholdMs) {
          break;
        }
      } else if (!responseAppeared && Date.now() - startTime > maxWaitForResponseMs) {
        // No response appeared within the grace period — give up
        break;
      }

      if (responseAppeared) {
        const streaming = await this.isStreaming(frame);
        if (!streaming && Date.now() - lastChangeTime > stabilityThresholdMs) {
          break;
        }
      }

      await new Promise(resolve => setTimeout(resolve, GeminiAdapter.STREAMING_POLL_INTERVAL_MS));
    }

    // Calculate duration
    const durationMs = Date.now() - startTime;

    // Step 5: Yield 'completed' event
    yield { event: 'completed', durationMs } as ChatStreamEvent;
  }

  /**
   * Extract the last model response directly from the DOM.
   * Used as a fallback when the MutationObserver doesn't capture content,
   * for example when Gemini renders the response without triggering
   * the specific mutations we observe.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @returns The text content of the last model response, or empty string
   */
  private async extractLastResponseContent(frame: Frame): Promise<string> {
    return frame.evaluate(() => {
      // Strategy 1: Look for markdown content within model response turns.
      // Gemini renders model responses with markdown-rendered content inside
      // elements with class names containing "markdown" or within message
      // containers that have model role indicators.
      const markdownSelectors = [
        // Gemini's rendered markdown content area
        '[data-message-role="model"] .markdown',
        '[data-message-role="model"] [class*="markdown"]',
        '[data-message-role="model"] [class*="response-content"]',
        // The model turn's inner content (avoid outer UI labels)
        'message-content[data-message-author-role="model"]',
        '.model-response-text',
      ];
      for (const sel of markdownSelectors) {
        const elements = document.querySelectorAll(sel);
        if (elements.length > 0) {
          const last = elements[elements.length - 1];
          const text = last.textContent?.trim();
          if (text) return text;
        }
      }

      // Strategy 2: Find the last model turn container and extract only
      // the inner content, skipping header/label elements.
      const modelTurns = document.querySelectorAll('[data-message-role="model"]');
      if (modelTurns.length > 0) {
        const lastTurn = modelTurns[modelTurns.length - 1];
        // Try to find the content area within the turn, skipping labels
        const contentArea =
          lastTurn.querySelector('[class*="content"]') ||
          lastTurn.querySelector('[class*="text"]') ||
          lastTurn.querySelector('p') ||
          lastTurn.querySelector('div > div');
        if (contentArea) {
          const text = contentArea.textContent?.trim();
          if (text) return text;
        }
        // Fallback: use the full turn text but it may include labels
        const text = lastTurn.textContent?.trim();
        if (text) return text;
      }

      // Strategy 3: Broad fallback — find the last substantial text block
      // that looks like a response (not a UI control).
      const candidates = document.querySelectorAll(
        '[class*="response"] p, [class*="model"] p, [class*="answer"] p, [class*="markdown"] p',
      );
      if (candidates.length > 0) {
        // Collect all paragraph text from the last response area
        const texts: string[] = [];
        for (const el of candidates) {
          const t = el.textContent?.trim();
          if (t) texts.push(t);
        }
        if (texts.length > 0) return texts.join('\n');
      }

      return '';
    });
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
    // Activate Deep Research mode.
    // In the current Gemini UI, Deep Research is accessed via:
    // 1. Click "Tools" button at the bottom of the prompt area
    // 2. Select "Deep Research" from the popup menu
    const page = frame.page();
    let toggled = false;

    // Strategy 1: Click "Tools" button then "Deep Research" menu item
    const toolsSelectors = [
      'button:has-text("Tools")',
      'button[aria-label="Tools"]',
      '[role="button"]:has-text("Tools")',
    ];

    for (const toolsSel of toolsSelectors) {
      const toolsBtn = await frame.$(toolsSel);
      if (toolsBtn) {
        await toolsBtn.click();
        await page.waitForTimeout(500);

        // Now find "Deep Research" in the popup menu
        const menuSelectors = [
          'text=Deep Research',
          'text=Deep research',
          '[role="menuitem"]:has-text("Deep Research")',
          '[role="option"]:has-text("Deep Research")',
          'button:has-text("Deep Research")',
        ];

        for (const menuSel of menuSelectors) {
          try {
            const menuItem = await frame.$(menuSel);
            if (menuItem && (await menuItem.isVisible())) {
              await menuItem.click();
              await page.waitForTimeout(500);
              toggled = true;
              break;
            }
          } catch {
            // Selector might not be valid, skip
          }
        }

        if (toggled) break;

        // Menu didn't have "Deep Research" — try finding it via evaluate
        // to avoid matching sidebar text
        const clickResult = await frame.evaluate(() => {
          const allEls = document.querySelectorAll('*');
          for (const el of allEls) {
            const text = el.textContent?.trim();
            if (text && /^Deep [Rr]esearch$/.test(text) && el.children.length === 0) {
              const rect = (el as HTMLElement).getBoundingClientRect();
              if (rect.width > 0 && rect.height > 0) {
                (el as HTMLElement).click();
                return 'clicked';
              }
            }
          }
          return 'not-found';
        });

        if (clickResult === 'clicked') {
          await page.waitForTimeout(500);
          toggled = true;
          break;
        }

        // Close the menu if nothing was found
        await page.keyboard.press('Escape');
      }
    }

    // Strategy 2: Direct toggle selectors (older UI)
    if (!toggled) {
      const directSelectors = [
        geminiResearchSelectors.toggle,
        'button:has-text("Deep Research")',
        '[data-testid*="deep-research"]',
      ];

      for (const sel of directSelectors) {
        const el = await frame.$(sel);
        if (el) {
          await el.click();
          await page.waitForTimeout(200);
          toggled = true;
          break;
        }
      }
    }

    if (!toggled) {
      // Include diagnostic info in the error for debugging
      const diagElements = await frame
        .evaluate(() => {
          const btns = Array.from(
            document.querySelectorAll('button, [role="button"], [role="menuitem"]'),
          );
          return btns.slice(0, 25).map(b => {
            const text = b.textContent?.trim().substring(0, 50) || '';
            const ariaLabel = b.getAttribute('aria-label') || '';
            return `${b.tagName}[${ariaLabel}]:${text}`;
          });
        })
        .catch(() => [] as string[]);
      throw ChatError.elementNotFound(
        'Deep Research toggle',
        `Tried Tools → Deep Research menu and direct selectors. Elements: ${JSON.stringify(diagElements)}`,
      );
    }

    // Take a screenshot to verify deep research mode is active
    try {
      await frame
        .page()
        .screenshot({ path: '/tmp/gemini-deep-research-toggle.png', fullPage: false });
    } catch {
      /* ignore screenshot errors */
    }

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
    for await (const event of this.submitPrompt(frame, query, { timeout, deepResearch: true })) {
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
export { getGeminiUsageInfo, parseGeminiQuotaPayload } from './usage.js';

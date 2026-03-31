/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ChatGPT adapter for browser automation.
 * Implements the ChatServiceAdapter interface for the ChatGPT web interface.
 *
 * Supported features:
 * - Login verification
 * - Model selection (GPT-4o, GPT-4o-mini, o1, o3)
 * - Web search toggle
 * - File upload
 * - Voice input
 * - Chat history management
 * - Chat export and sharing
 *
 * @see ChatGPT.status.md for the full design specification and milestones
 */

import type { Frame } from 'playwright';
import { ChatServiceAdapter, MessageRole, ChatSession } from '../base-adapter.js';
import type { Selector } from '../selector.js';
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
  type ExportFormat,
  type ExportedChat,
} from '../types.js';
import {
  chatGptSelectors,
  chatGptAuthSelectors,
  chatGptHistorySelectors,
  chatGptFeatureSelectors,
} from './selectors.js';
import { ChatError } from '../errors.js';

/**
 * ChatGPT adapter for browser automation.
 * Extends ChatServiceAdapter to provide ChatGPT-specific functionality.
 *
 * This adapter automates the ChatGPT web interface at https://chatgpt.com
 * for prompt submission, response streaming, and conversation management.
 */
export class ChatGptAdapter extends ChatServiceAdapter {
  /** Unique service identifier */
  readonly serviceId = 'chatgpt';

  /** Human-readable service name */
  readonly displayName = 'ChatGPT';

  /** Primary URL for the ChatGPT web interface */
  readonly primaryUrl = 'https://chatgpt.com';

  /**
   * Features supported by ChatGPT on free tier.
   * Additional features (ExtendedThinking, DeepResearch, AgentMode, etc.)
   * are available on Plus/Pro tiers and detected dynamically.
   */
  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.WebSearch,
    ChatFeature.FileUpload,
    ChatFeature.VoiceInput,
    ChatFeature.ModelSelection,
    ChatFeature.ChatHistory,
    ChatFeature.ChatExport,
    ChatFeature.ChatSharing,
  ]);

  /**
   * Check if a specific feature is supported.
   *
   * @param feature - The feature to check
   * @returns True if the feature is supported
   */
  supports(feature: ChatFeature): boolean {
    return ChatGptAdapter.SUPPORTED_FEATURES.has(feature);
  }

  /**
   * Get all supported features.
   *
   * @returns Set of supported features
   */
  supportedFeatures(): Set<ChatFeature> {
    return new Set(ChatGptAdapter.SUPPORTED_FEATURES);
  }

  /**
   * Get available models on ChatGPT.
   * Returns models available to free users; Plus/Pro users may have additional models.
   *
   * @returns Array of available models
   */
  availableModels(): ModelInfo[] {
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

  // ============================================================================
  // Selectors
  // ============================================================================

  inputSelector(): Selector {
    return chatGptSelectors.input;
  }

  submitSelector(): Selector {
    return chatGptSelectors.submit;
  }

  stopSelector(): Selector | null {
    return chatGptSelectors.stop;
  }

  responseContainerSelector(): Selector {
    return chatGptSelectors.responseContainer;
  }

  messageSelector(role: MessageRole): Selector {
    switch (role) {
      case MessageRole.User:
        return chatGptSelectors.userMessage;
      case MessageRole.Assistant:
        return chatGptSelectors.assistantMessage;
      case MessageRole.System:
        return chatGptSelectors.systemMessage;
    }
  }

  streamingIndicatorSelector(): Selector | null {
    return chatGptSelectors.streamingIndicator;
  }

  sidebarSelector(): Selector {
    return chatGptHistorySelectors.sidebar;
  }

  chatItemSelector(): Selector {
    return chatGptHistorySelectors.chatItem;
  }

  newChatSelector(): Selector {
    return chatGptHistorySelectors.newChat;
  }

  // ============================================================================
  // Authentication
  // ============================================================================

  /**
   * Verify the login status for ChatGPT.
   * Checks for logged-in indicators (profile button, user avatar) or
   * logged-out indicators (login button, sign up button).
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns Login status indicating authenticated, not_authenticated, or unknown
   */
  async verifyLogin(frame: Frame): Promise<LoginStatus> {
    // Check for logged-in indicators
    for (const selector of chatGptAuthSelectors.loggedIn) {
      try {
        const element = await frame.$(selector);
        if (element) {
          // Try to extract username from profile area
          const username = await this.extractUsername(frame);
          return { status: 'authenticated', username };
        }
      } catch {
        // Selector might fail, continue checking
        continue;
      }
    }

    // Check for logged-out indicators
    for (const selector of chatGptAuthSelectors.loggedOut) {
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
   * Attempt to extract the username from the profile area.
   * This is a best-effort operation; returns undefined if username cannot be found.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns The username if found, undefined otherwise
   */
  private async extractUsername(frame: Frame): Promise<string | undefined> {
    try {
      // Try to find username in profile button or nearby elements
      // ChatGPT may show username in various places depending on UI version
      const profileButton = await frame.$('[data-testid="profile-button"]');
      if (profileButton) {
        const text = await profileButton.textContent();
        if (text && text.trim()) {
          return text.trim();
        }
      }

      // Try aria-label which may contain username
      const profileWithLabel = await frame.$('button[aria-label*="profile"]');
      if (profileWithLabel) {
        const label = await profileWithLabel.getAttribute('aria-label');
        if (label && label.includes("'s")) {
          // Extract name from "User's profile" pattern
          const match = label.match(/^([^']+)'s/);
          if (match) {
            return match[1].trim();
          }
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
   * Controls how often we check for new DOM mutations during streaming.
   */
  private static readonly STREAMING_POLL_INTERVAL_MS = 50;

  /**
   * Additional grace period for transient ChatGPT status text before giving up.
   */
  private static readonly STATUS_STABILITY_THRESHOLD_MS = 30000;

  /**
   * Resolve how long prompt submission should wait for useful output.
   *
   * Regular ChatGPT replies can take longer than 30 seconds when the service is
   * busy or when higher-effort models are selected. In those cases we should
   * continue waiting up to the caller-specified timeout instead of treating a
   * status-only placeholder as a completed response.
   */
  static responseWaitThresholds(timeoutMs: number, deepResearch?: boolean): {
    stabilityThresholdMs: number;
    statusStabilityThresholdMs: number;
    maxWaitForResponseMs: number;
  } {
    const stabilityThresholdMs = deepResearch ? 60000 : 2000;
    return {
      stabilityThresholdMs,
      statusStabilityThresholdMs: deepResearch
        ? Math.max(ChatGptAdapter.STATUS_STABILITY_THRESHOLD_MS, stabilityThresholdMs)
        : timeoutMs,
      maxWaitForResponseMs: timeoutMs,
    };
  }

  /**
   * Submit a prompt and receive streaming events.
   *
   * This method:
   * 1. Types the prompt into the input field
   * 2. Clicks the send button
   * 3. Yields a 'started' event
   * 4. Sets up MutationObserver on the response container
   * 5. While streaming:
   *    - Yields 'text_delta' for each DOM mutation that adds text
   * 6. Yields 'completed' when a meaningful response stabilizes, or 'failed'
   *    if the timeout expires without any usable assistant text
   *
   * The streaming observation uses a MutationObserver in the page context to
   * capture text changes as they appear in the assistant's response container.
   * This enables yielding incremental text_delta events during streaming rather
   * than waiting for the entire response to complete.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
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

    // Step 1: Type the prompt into the input field
    await this.typeIntoInput(frame, prompt);

    // Step 2: Click the send button, fall back to pressing Enter
    try {
      await this.clickSubmit(frame);
    } catch {
      await frame.page().keyboard.press('Enter');
    }

    // Step 3: Yield 'started' event
    yield { event: 'started', timestamp: new Date() } as ChatStreamEvent;

    // Step 4: Poll the DOM directly for response content.
    // This is more resilient to UI changes than MutationObserver.
    let lastContent = '';
    let lastChangeTime = Date.now();
    let responseAppeared = false;
    let lastObservedRaw = '';
    let lastObservedRawChangeTime = Date.now();
    let sawAssistantActivity = false;
    const { stabilityThresholdMs, statusStabilityThresholdMs, maxWaitForResponseMs } =
      ChatGptAdapter.responseWaitThresholds(timeout, options?.deepResearch);

    while (Date.now() - startTime < timeout) {
      const responseState = await this.extractLastResponseState(frame, {
        deepResearch: options?.deepResearch,
      });
      const { rawText, meaningfulText: content } = responseState;

      if (rawText && rawText !== prompt && !prompt.startsWith(rawText) && rawText !== lastObservedRaw) {
        lastObservedRaw = rawText;
        lastObservedRawChangeTime = Date.now();
        sawAssistantActivity = true;
      }

      if (content && content !== prompt && !prompt.startsWith(content)) {
        if (content !== lastContent) {
          const delta =
            lastContent && content.startsWith(lastContent)
              ? content.substring(lastContent.length)
              : content;

          if (!responseAppeared) {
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
      } else if (!sawAssistantActivity && Date.now() - startTime > maxWaitForResponseMs) {
        // For deep research, check if research is still in progress before
        // giving up. The stop button disappears early but the research
        // continues in the background (shown as a progress bar/plan).
        if (options?.deepResearch) {
          const researchActive = await this.isDeepResearchActive(frame);
          if (researchActive) {
            // Research is still running; sleep and keep waiting
            await new Promise(resolve => setTimeout(resolve, 5000));
            continue;
          }
        }
        break;
      }

      if (responseAppeared) {
        const streaming = await this.isStreaming(frame);
        if (!streaming && Date.now() - lastChangeTime > stabilityThresholdMs) {
          break;
        }
      } else if (sawAssistantActivity) {
        const streaming = await this.isStreaming(frame);
        if (!streaming && Date.now() - lastObservedRawChangeTime > statusStabilityThresholdMs) {
          break;
        }
      }

      // Poll less frequently for deep research (every 5s instead of 50ms)
      // since research runs for 10-30 minutes.
      const pollMs = options?.deepResearch ? 5000 : ChatGptAdapter.STREAMING_POLL_INTERVAL_MS;
      await new Promise(resolve => setTimeout(resolve, pollMs));
    }

    const durationMs = Date.now() - startTime;
    if (!lastContent.trim()) {
      const statusDetail = lastObservedRaw
        ? ` Last visible assistant text was: ${JSON.stringify(lastObservedRaw)}.`
        : '';
      yield {
        event: 'failed',
        error: `No meaningful response captured before timeout of ${timeout} ms.${statusDetail}`,
        errorCode: 'EmptyResponse',
        recoverable: true,
      } as ChatStreamEvent;
      return;
    }
    yield { event: 'completed', durationMs } as ChatStreamEvent;
  }

  /**
   * Normalize extracted assistant text so control chrome does not leak into
   * the captured answer.
   */
  private static normalizeExtractedText(text: string): string {
    return text
      .replace(/\u200B/g, '')
      .replace(/\r/g, '')
      .replace(/[ \t]+\n/g, '\n')
      .replace(/\n{3,}/g, '\n\n')
      .replace(/[ \t]{2,}/g, ' ')
      .trim();
  }

  /**
   * Detect short transient status text that ChatGPT renders before the real
   * answer appears.
   */
  private static looksLikeTransientStatus(text: string): boolean {
    const normalized = ChatGptAdapter.normalizeExtractedText(text).toLowerCase();
    if (!normalized) {
      return true;
    }

    const compact = normalized.replace(/\s+/g, ' ');
    if (
      compact.includes('researching...') ||
      compact.includes('stop research') ||
      compact.includes('stop generating') ||
      compact.includes('stop response')
    ) {
      return true;
    }

    if (
      /^(i(?:'|’)?m|i am)\s+(checking|reviewing|investigating|working|updating|analyzing|producing)\b/.test(
        compact,
      ) &&
      compact.length < 400
    ) {
      return true;
    }

    return (
      compact.startsWith('producing the brief') ||
      compact.startsWith('working on the recovery') ||
      compact.startsWith('updating the research plan')
    );
  }

  /**
   * Extract the last assistant response from the DOM.
   *
   * Returns both the raw visible assistant text and a filtered meaningful
   * version that excludes transient ChatGPT status text.
   */
  private async extractLastResponseState(
    frame: Frame,
    options?: { deepResearch?: boolean },
  ): Promise<{ rawText: string; meaningfulText: string }> {
    // For deep research, the report is rendered inside a nested iframe
    // (about:blank frame named "root" inside the deep research sandbox).
    if (options?.deepResearch) {
      const page = frame.page();
      const allFrames = page.frames();
      for (const f of allFrames) {
        if (f === page.mainFrame()) continue;
        try {
          const text = await f.evaluate(() => {
            const body = document.body;
            if (!body) return '';
            // Use innerText (respects visibility) to avoid animation noise
            const content = body.innerText?.trim() || '';
            if (content.length < 50) return '';
            // Strip the "Research completed in N · X citations · Y searches"
            // header and the number ticker noise (digit sequences like "0\n1\n2...9")
            const cleaned = content
              .replace(/^Research completed in.*?searches\s*/s, '')
              // Remove remaining ticker digit sequences
              .replace(/(\d\n){5,}/g, '')
              .trim();
            return cleaned;
          });
          // Only return content if it's substantial (not just research plan steps).
          // During active research, the frame shows the plan (~300 chars);
          // the final report is typically 1000+ chars.
          const normalized = ChatGptAdapter.normalizeExtractedText(text);
          if (normalized.length > 500 && !ChatGptAdapter.looksLikeTransientStatus(normalized)) {
            return { rawText: normalized, meaningfulText: normalized };
          }
        } catch {
          /* cross-origin or detached frame */
        }
      }
    }

    const rawText = ChatGptAdapter.normalizeExtractedText(
      await frame.evaluate(() => {
        const normalizeText = (value: string): string =>
          value
            .replace(/\u200B/g, '')
            .replace(/\r/g, '')
            .replace(/[ \t]+\n/g, '\n')
            .replace(/\n{3,}/g, '\n\n')
            .replace(/[ \t]{2,}/g, ' ')
            .trim();

        const extractVisibleText = (root: Element | null): string => {
          if (!root) {
            return '';
          }

          const clone = root.cloneNode(true) as Element;
          clone
            .querySelectorAll(
              [
                'button',
                'nav',
                'script',
                'style',
                'svg',
                '[role="button"]',
                '[role="status"]',
                '[aria-hidden="true"]',
                '[data-testid="stop-button"]',
              ].join(', '),
            )
            .forEach(node => node.remove());

          const text = (clone as HTMLElement).innerText || clone.textContent || '';
          return normalizeText(text);
        };

        // Strategy 1: ChatGPT's data-message-author-role attribute
        const assistantMessages = document.querySelectorAll('[data-message-author-role="assistant"]');
        if (assistantMessages.length > 0) {
          const last = assistantMessages[assistantMessages.length - 1];
          const markdownCandidates = [
            last.querySelector('.markdown'),
            last.querySelector('[class*="markdown"]'),
            last.querySelector('.prose'),
            last.querySelector('[data-testid="conversation-turn-response"]'),
          ];

          for (const candidate of markdownCandidates) {
            const text = extractVisibleText(candidate);
            if (text) {
              return text;
            }
          }

          const text = extractVisibleText(last);
          if (text) {
            return text;
          }
        }

        // Strategy 2: Look for assistant response containers
        const responseSelectors = [
          '[data-testid="conversation-turn-response"]',
          '.agent-turn .markdown',
          '.group\\/conversation-turn .markdown',
        ];
        for (const sel of responseSelectors) {
          const elements = document.querySelectorAll(sel);
          if (elements.length > 0) {
            const last = elements[elements.length - 1];
            const text = extractVisibleText(last);
            if (text) {
              return text;
            }
          }
        }

        // Strategy 3: Last markdown content block
        const markdownBlocks = document.querySelectorAll('.markdown, .prose');
        if (markdownBlocks.length > 0) {
          const last = markdownBlocks[markdownBlocks.length - 1];
          const text = extractVisibleText(last);
          if (text) {
            return text;
          }
        }

        return '';
      }),
    );

    return {
      rawText,
      meaningfulText: ChatGptAdapter.looksLikeTransientStatus(rawText) ? '' : rawText,
    };
  }

  /**
   * Set up a MutationObserver in the page to capture streaming text changes.
   *
   * The observer watches the response container for:
   * - childList changes (new nodes added)
   * - characterData changes (text content modifications)
   * - subtree changes (changes in any descendant nodes)
   *
   * Captured text is stored in a window-scoped array that can be polled
   * via pollStreamingObserver().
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
        // Type for our window-stored observer data
        // Using a record to store observer state in a type-safe way
        type ObserverStore = Record<string, string[] | (() => void) | undefined>;
        const win = window as unknown as { __observerStore?: ObserverStore };
        if (!win.__observerStore) {
          win.__observerStore = {};
        }
        const store = win.__observerStore;

        // Find the container to observe
        const container = document.querySelector(selector);
        if (!container) {
          // If container not found, create empty arrays to avoid errors
          store[id] = [];
          store[`${id}_stop`] = () => {};
          return;
        }

        // Array to collect text updates
        const events: string[] = [];
        store[id] = events;

        // Create the MutationObserver
        const observer = new MutationObserver(mutations => {
          for (const mutation of mutations) {
            if (mutation.type === 'childList') {
              // Check for new assistant message containers
              for (const node of mutation.addedNodes) {
                if (node.nodeType === Node.ELEMENT_NODE) {
                  const element = node as Element;
                  // Check if this is an assistant message container
                  if (element.getAttribute('data-message-author-role') === 'assistant') {
                    // Get initial text content
                    const text = element.textContent || '';
                    if (text) {
                      events.push(text);
                    }
                  }
                  // Check if it contains an assistant message
                  const assistantMsg = element.querySelector?.(
                    '[data-message-author-role="assistant"]',
                  );
                  if (assistantMsg) {
                    const text = assistantMsg.textContent || '';
                    if (text) {
                      events.push(text);
                    }
                  }
                }
                // Handle text nodes added directly
                if (node.nodeType === Node.TEXT_NODE) {
                  const text = node.textContent || '';
                  if (text) {
                    events.push(text);
                  }
                }
              }
            } else if (mutation.type === 'characterData') {
              // Text content was modified - capture the new value
              const text = mutation.target.textContent || '';
              if (text) {
                events.push(text);
              }
            }
          }
        });

        // Observe the container with all relevant mutation types
        observer.observe(container, {
          childList: true, // Watch for new child elements
          subtree: true, // Watch all descendants
          characterData: true, // Watch text content changes
        });

        // Store the stop function for cleanup
        store[`${id}_stop`] = () => observer.disconnect();
      },
      { selector: containerSelector, id: observerId },
    );
  }

  /**
   * Poll the streaming observer for new text content.
   *
   * Retrieves any text that has been captured by the MutationObserver since
   * the last poll, and clears the capture array.
   *
   * @param frame - The Playwright Frame containing the observer
   * @param observerId - Unique identifier for the observer instance
   * @returns Array of text strings captured since last poll
   */
  private async pollStreamingObserver(frame: Frame, observerId: string): Promise<string[]> {
    return await frame.evaluate(id => {
      // Type for our window-stored observer data
      type ObserverStore = Record<string, string[] | (() => void) | undefined>;
      const win = window as unknown as { __observerStore?: ObserverStore };
      const store = win.__observerStore;
      if (!store) {
        return [];
      }
      const arr = store[id] as string[] | undefined;
      if (!arr) {
        return [];
      }
      // Copy and clear the array
      const result = [...arr];
      arr.length = 0;
      return result;
    }, observerId);
  }

  /**
   * Clean up the streaming observer by disconnecting it and removing references.
   *
   * @param frame - The Playwright Frame containing the observer
   * @param observerId - Unique identifier for the observer instance
   */
  private async cleanupStreamingObserver(frame: Frame, observerId: string): Promise<void> {
    await frame.evaluate(id => {
      // Type for our window-stored observer data
      type ObserverStore = Record<string, string[] | (() => void) | undefined>;
      const win = window as unknown as { __observerStore?: ObserverStore };
      const store = win.__observerStore;
      if (!store) {
        return;
      }
      // Call the stop function to disconnect the observer
      const stopFn = store[`${id}_stop`] as (() => void) | undefined;
      if (stopFn) {
        stopFn();
      }
      // Clean up references by setting to undefined (safer than delete)
      store[id] = undefined;
      store[`${id}_stop`] = undefined;
    }, observerId);
  }

  /**
   * Check if a response is currently being generated.
   *
   * Checks for the presence of the stop button, which is only visible
   * during active response generation/streaming.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns True if streaming is in progress (stop button visible)
   */
  async isStreaming(frame: Frame): Promise<boolean> {
    const stopSelectorObj = this.stopSelector();
    if (!stopSelectorObj) {
      return false;
    }

    // Cast to SelectorBuilder to access findOn method
    const builder = stopSelectorObj as import('../selector.js').SelectorBuilder;
    const stopButton = await builder.findOn(frame);

    if (!stopButton) {
      return false;
    }

    // Check if the stop button is visible (not hidden via display:none or similar)
    const isVisible = await stopButton.isVisible();
    return isVisible;
  }

  /**
   * Check if a deep research session is still actively running.
   * Deep research has its own progress UI (plan steps, progress bar,
   * "Seeking more authoritative sources..." text) that persists even
   * after the stop button disappears.
   */
  private async isDeepResearchActive(frame: Frame): Promise<boolean> {
    return frame.evaluate(() => {
      // Check for progress indicators in the main page (not iframe).
      // During active research, ChatGPT shows a research plan card with
      // progress text like "Seeking more authoritative sources..." or
      // "Clarifying..." and a search counter like "63 searches".
      const candidates = document.querySelectorAll('span, p, div');
      for (const el of candidates) {
        const text = el.textContent?.trim() || '';
        if (text.length > 5 && text.length < 150) {
          if (
            text.includes('Seeking') ||
            text.includes('Searching') ||
            text.includes('Clarifying') ||
            text.includes('Researching') ||
            text.includes('Analyzing') ||
            text.includes('Addressing') ||
            text.includes('Investigating') ||
            text.includes('Compiling') ||
            text.includes('Synthesizing') ||
            text.includes('Stop research')
          ) {
            return true;
          }
        }
      }
      // Also check: if "Research completed" text exists, research is done
      for (const el of candidates) {
        const text = el.textContent?.trim() || '';
        if (text.includes('Research completed')) return false;
      }
      return false;
    });
  }

  /**
   * Stop the current generation.
   *
   * Clicks the stop button if it is visible, which cancels the ongoing
   * response generation.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   */
  async stopGeneration(frame: Frame): Promise<void> {
    const stopSelectorObj = this.stopSelector();
    if (!stopSelectorObj) {
      return;
    }

    // Cast to SelectorBuilder to access findOn method
    const builder = stopSelectorObj as import('../selector.js').SelectorBuilder;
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
   * Extracts messages from the page by:
   * 1. Finding all elements with data-message-author-role attribute
   * 2. Extracting the role (user, assistant, system) from the attribute
   * 3. Extracting the text content as the message body
   * 4. Optionally extracting message ID from data-message-id attribute
   *
   * Messages are returned in document order (top to bottom).
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns Array of ChatMessage objects in conversation order
   */
  async enumerateMessages(frame: Frame): Promise<ChatMessage[]> {
    // Find all message elements with the data-message-author-role attribute
    // This selector matches user, assistant, and system messages
    const messageElements = await frame.$$('[data-message-author-role]');

    const messages: ChatMessage[] = [];

    for (const element of messageElements) {
      // Extract the role from the data-message-author-role attribute
      const roleAttr = await element.getAttribute('data-message-author-role');
      if (!roleAttr) {
        continue;
      }

      // Map the role string to MessageRole enum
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
          // Skip unknown roles
          continue;
      }

      // Extract the message content from the element's text content
      const content = (await element.textContent())?.trim() ?? '';

      // Extract the message ID if available (from data-message-id attribute)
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
  // Chat History
  // ============================================================================

  /**
   * List available chat sessions from the sidebar.
   *
   * Extracts chat history from the sidebar by:
   * 1. Waiting for the sidebar to be visible
   * 2. Finding all chat items using the chatItem selector
   * 3. Extracting id, title, and url from each chat item
   *
   * The chat ID is extracted from the href attribute, which follows
   * the pattern `/c/{uuid}` for ChatGPT conversations.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param options - Optional listing options (limit, etc.)
   * @returns Array of ChatSummary objects representing available chats
   */
  async listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    // Get the chat item selector (which is a SelectorBuilder that can find all elements)
    const chatItemSelectorObj = this.chatItemSelector();

    // Find all chat items in the sidebar
    // The selector returns elements matching 'a[href^="/c/"]' or '[data-testid="conversation-item"]'
    const chatElements = await (
      chatItemSelectorObj as import('../selector.js').SelectorBuilder
    ).findAllOn(frame);

    const chats: ChatSummary[] = [];

    for (const element of chatElements) {
      // Extract href attribute to get the chat URL and ID
      const href = await element.getAttribute('href');

      // Extract chat ID from href (format: /c/{uuid})
      let id: string | undefined;
      if (href) {
        // Match the chat ID from the URL path
        const match = href.match(/\/c\/([^/?#]+)/);
        if (match) {
          id = match[1];
        }
      }

      // Skip items without a valid chat ID
      if (!id) {
        continue;
      }

      // Extract the title from the text content of the element
      const title = await element.textContent();

      // Build the full URL from the href
      // For the mock server, use relative URL; for real ChatGPT, it would be full URL
      const url = href ?? undefined;

      chats.push({
        id,
        title: title?.trim() || undefined,
        url,
      });
    }

    // Apply limit if specified in options
    if (options?.limit !== undefined && options.limit >= 0) {
      return chats.slice(0, options.limit);
    }

    return chats;
  }

  /**
   * Load a specific chat by ID.
   *
   * Loads a chat conversation by:
   * 1. Navigating to the chat URL at /c/{chatId}
   * 2. Waiting for the page to load
   * 3. Waiting for messages to be visible in the DOM
   * 4. Enumerating all messages in the chat
   * 5. Creating and returning a ChatSession with the loaded messages
   *
   * @param frame - The Playwright Frame to navigate
   * @param chatId - The unique identifier for the chat to load
   * @returns A ChatSession containing the loaded messages
   */
  async loadChat(frame: Frame, chatId: string): Promise<ChatSession> {
    // Construct the chat URL using the base URL pattern
    // ChatGPT uses the format: https://chatgpt.com/c/{chatId}
    // For testing with mock server, we use relative URL which gets resolved
    // relative to the current page's base URL
    const chatUrl = `/c/${chatId}`;

    // Navigate to the chat URL
    await frame.goto(chatUrl, { waitUntil: 'domcontentloaded' });

    // Wait for messages to load in the DOM
    // Try to wait for at least one message element to appear
    // This ensures the chat content has been rendered
    try {
      await frame.waitForSelector('[data-message-author-role]', {
        state: 'attached',
        timeout: 10000,
      });
    } catch {
      // If no messages found within timeout, the chat might be empty
      // This is valid - new chats have no messages
    }

    // Enumerate all messages in the chat
    const messages = await this.enumerateMessages(frame);

    // Extract the chat title from the page if available
    // Try to find the title from the document title or a heading element
    let title: string | null = null;
    try {
      // Try to get the document title (usually "Chat Title | ChatGPT")
      const pageTitle = await frame.title();
      if (pageTitle && !pageTitle.includes('ChatGPT')) {
        // If the page title doesn't just say "ChatGPT", use it
        title = pageTitle.replace(' | ChatGPT', '').trim();
      } else if (pageTitle && pageTitle.includes(' - ')) {
        // Some formats use "Chat Title - ChatGPT"
        title = pageTitle.split(' - ')[0].trim();
      }
    } catch {
      // Title extraction failed, leave as null
    }

    // Get the current URL to store in the session
    const currentUrl = frame.url();

    // Create and return a ChatSession with the loaded data
    return new ChatSession(chatId, title, this.serviceId, currentUrl, messages, this, frame);
  }

  /**
   * Create a new chat session.
   *
   * Creates a new chat by:
   * 1. Clicking the new chat button in the sidebar
   * 2. Waiting for the chat interface to reset (URL changes to / or messages clear)
   * 3. Verifying the input field is empty and ready for typing
   * 4. Returning a new ChatSession with empty messages
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns A new ChatSession with no messages
   * @throws ChatError with code 'ElementNotFound' if new chat button cannot be found
   */
  async newChat(frame: Frame): Promise<ChatSession> {
    // Get the new chat selector (SelectorBuilder)
    const newChatSelectorObj = this.newChatSelector() as import('../selector.js').SelectorBuilder;

    // Click the new chat button - this will navigate to a new chat
    const newChatButton = await newChatSelectorObj.waitOn(frame, { timeout: 10000 });
    await newChatButton.click();

    // Wait for the URL to change to / or for the page to load
    // ChatGPT navigates to the root URL when creating a new chat
    // Wait a brief moment for navigation to start
    await frame.page()?.waitForTimeout(500);

    // Wait for the input field to be available - this indicates the chat interface is ready
    const inputSelectorObj = this.inputSelector() as import('../selector.js').SelectorBuilder;
    const inputElement = await inputSelectorObj.waitOn(frame, { timeout: 10000 });

    // Verify the input is empty (clear it if needed for a fresh state)
    // Use string function evaluation to avoid TypeScript DOM type issues
    // The evaluate function runs in browser context where DOM types are available
    const inputValue = await inputElement.evaluate(
      /* istanbul ignore next */
      // eslint-disable-next-line @typescript-eslint/no-explicit-any
      (el: any) => ('value' in el ? el.value : (el.textContent ?? '')),
    );

    // If there's content in the input, clear it for a fresh start
    if (inputValue.trim()) {
      await inputElement.evaluate(
        /* istanbul ignore next */
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        (el: any) => {
          if ('value' in el) {
            el.value = '';
          } else {
            el.textContent = '';
          }
        },
      );
    }

    // Get the current URL
    const currentUrl = frame.url();

    // Generate a unique ID for the new chat
    // For a fresh chat, we use a timestamp-based ID since no server-side ID exists yet
    // The ID will be updated if/when the user sends a message and the server assigns a real ID
    const newChatId = `new-chat-${Date.now()}`;

    // Create and return a ChatSession with no messages
    // The session has no messages since it's a fresh chat
    return new ChatSession(
      newChatId,
      null, // No title for a new chat
      this.serviceId,
      currentUrl,
      [], // Empty messages array
      this,
      frame,
    );
  }

  // ============================================================================
  // Model Selection (M-ChatGPT-6)
  // ============================================================================

  /**
   * Default timeout for model selection operations (ms).
   */
  private static readonly MODEL_SELECTION_TIMEOUT_MS = 10000;

  /**
   * Get the currently selected model.
   *
   * Extracts the current model from the model selector button.
   * The button displays the model name, which is mapped back to the model ID.
   *
   * ChatGPT's model selector button typically contains:
   * - The current model name as text content (e.g., "GPT-4o", "GPT-4o mini")
   * - A data attribute indicating the model ID
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns The model ID (e.g., 'gpt-4o', 'gpt-4o-mini') or null if not determinable
   */
  async currentModel(frame: Frame): Promise<string | null> {
    // Find the model selector button using the feature selector
    const modelSelectorButton = await frame.$(chatGptFeatureSelectors.modelSelectorButton);

    if (!modelSelectorButton) {
      // Model selector not found - might be on a page without it
      return null;
    }

    // Try to get the model ID from a data attribute first (most reliable)
    // ChatGPT might use data-testid="model-option-gpt-4o" or similar on the selected option
    const dataModel = await modelSelectorButton.getAttribute('data-current-model');
    if (dataModel) {
      return dataModel;
    }

    // Fall back to extracting from text content and mapping to model ID
    const textContent = await modelSelectorButton.textContent();
    if (!textContent) {
      return null;
    }

    // Normalize the display name and map to model ID
    const displayName = textContent.trim().toLowerCase();

    // Map display names to model IDs
    // This mapping should match the availableModels() definitions
    const displayNameToId: Record<string, string> = {
      'gpt-4o': 'gpt-4o',
      'gpt-4o mini': 'gpt-4o-mini',
      'gpt-4o-mini': 'gpt-4o-mini',
      o1: 'o1',
      o3: 'o3',
    };

    // Try exact match first
    if (displayNameToId[displayName]) {
      return displayNameToId[displayName];
    }

    // Try partial match (button might contain extra text like icons)
    for (const [name, id] of Object.entries(displayNameToId)) {
      if (displayName.includes(name)) {
        return id;
      }
    }

    // Could not determine the current model
    return null;
  }

  /**
   * Select a specific model by clicking the model selector dropdown and choosing the option.
   *
   * This method:
   * 1. Clicks the model selector button to open the dropdown
   * 2. Waits for the dropdown to appear
   * 3. Clicks the model option matching the requested modelId
   * 4. Waits for the dropdown to close (model selection applied)
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param modelId - The ID of the model to select (e.g., 'gpt-4o', 'gpt-4o-mini', 'o1', 'o3')
   * @throws ChatError with code 'ElementNotFound' if model selector or option not found
   * @throws ChatError with code 'Timeout' if dropdown doesn't appear or close in time
   */
  async selectModel(frame: Frame, modelId: string): Promise<void> {
    // Verify the model is valid
    const validModels = this.availableModels();
    const targetModel = validModels.find(m => m.id === modelId);
    if (!targetModel) {
      throw new ChatError(
        'ServiceError',
        `Invalid model ID: ${modelId}. Valid models: ${validModels.map(m => m.id).join(', ')}`,
        { modelId, validModels: validModels.map(m => m.id) },
      );
    }

    // Step 1: Click the model selector button to open the dropdown
    const modelSelectorButton = await frame.$(chatGptFeatureSelectors.modelSelectorButton);
    if (!modelSelectorButton) {
      throw ChatError.elementNotFound(
        'Model selector button',
        chatGptFeatureSelectors.modelSelectorButton,
      );
    }

    await modelSelectorButton.click();

    // Step 2: Wait for the dropdown to appear
    // The model options are identified by data-testid="model-option-{modelId}"
    // The modelOptionPrefix is '[data-testid="model-option-"]', so we need to insert the modelId
    // before the closing bracket
    const modelOptionSelector = `[data-testid="model-option-${modelId}"]`;

    try {
      await frame.waitForSelector(modelOptionSelector, {
        state: 'visible',
        timeout: ChatGptAdapter.MODEL_SELECTION_TIMEOUT_MS,
      });
    } catch {
      // Dropdown didn't appear or model option not found
      // Try to close any open dropdown and throw error
      const page = frame.page();
      if (page) {
        await page.keyboard.press('Escape');
      }
      throw ChatError.elementNotFound(`Model option for ${modelId}`, modelOptionSelector);
    }

    // Step 3: Click the model option
    const modelOption = await frame.$(modelOptionSelector);
    if (!modelOption) {
      // Should not happen since we waited for it, but handle defensively
      const page = frame.page();
      if (page) {
        await page.keyboard.press('Escape');
      }
      throw ChatError.elementNotFound(`Model option for ${modelId}`, modelOptionSelector);
    }

    await modelOption.click();

    // Step 4: Wait for the dropdown to close
    // The dropdown should close automatically after selection
    // We verify by checking that the model option is no longer visible
    try {
      await frame.waitForSelector(modelOptionSelector, {
        state: 'hidden',
        timeout: ChatGptAdapter.MODEL_SELECTION_TIMEOUT_MS,
      });
    } catch {
      // Dropdown didn't close - this might be okay if the selection still worked
      // Log a warning but don't fail
      console.warn('Model selection dropdown may not have closed properly');
    }

    // Verify the selection was applied by checking currentModel
    // Wait a brief moment for the UI to update
    await frame.page()?.waitForTimeout(100);

    const selectedModel = await this.currentModel(frame);
    if (selectedModel !== modelId) {
      // Selection might not have been applied correctly
      // Log a warning but don't fail (UI might show different format)
      console.warn(
        `Model selection may not have applied. Expected: ${modelId}, Got: ${selectedModel}`,
      );
    }
  }

  // ============================================================================
  // Web Search Toggle (M-ChatGPT-7)
  // ============================================================================

  /**
   * Check if web search is currently enabled.
   *
   * The web search toggle button uses aria-pressed to indicate its state:
   * - aria-pressed="true" means web search is enabled
   * - aria-pressed="false" means web search is disabled
   *
   * If the toggle doesn't have aria-pressed, we fall back to checking
   * for CSS classes that might indicate active state (e.g., 'active', 'enabled').
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns True if web search is enabled, false otherwise
   */
  async isWebSearchEnabled(frame: Frame): Promise<boolean> {
    // Find the search toggle button using the feature selector
    const searchToggle = await frame.$(chatGptFeatureSelectors.searchToggle);

    if (!searchToggle) {
      // Toggle not found - web search is not available/enabled
      return false;
    }

    // Check aria-pressed attribute (primary method)
    const ariaPressed = await searchToggle.getAttribute('aria-pressed');
    if (ariaPressed !== null) {
      return ariaPressed === 'true';
    }

    // Fallback: check for active CSS class
    const classList = await searchToggle.evaluate(el => Array.from(el.classList));
    const activeClasses = ['active', 'enabled', 'selected', 'toggled', 'on'];
    return activeClasses.some(cls => classList.includes(cls));
  }

  /**
   * Enable or disable web search for responses.
   *
   * This method toggles the web search feature by:
   * 1. Finding the search toggle button using the searchToggle selector
   * 2. Checking the current state via aria-pressed attribute
   * 3. Clicking the toggle if the current state differs from the desired state
   *
   * The toggle state persists for subsequent prompts until explicitly changed
   * or the page is refreshed.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param enabled - True to enable web search, false to disable
   * @throws ChatError with code 'ElementNotFound' if search toggle is not found
   */
  async setWebSearch(frame: Frame, enabled: boolean): Promise<void> {
    // Step 1: Find the search toggle button
    const searchToggle = await frame.$(chatGptFeatureSelectors.searchToggle);

    if (!searchToggle) {
      throw ChatError.elementNotFound('Search toggle button', chatGptFeatureSelectors.searchToggle);
    }

    // Step 2: Check current state
    const currentlyEnabled = await this.isWebSearchEnabled(frame);

    // Step 3: Click if state differs from desired
    if (currentlyEnabled !== enabled) {
      await searchToggle.click();

      // Wait a brief moment for the toggle state to update
      await frame.page()?.waitForTimeout(100);

      // Verify the toggle state changed
      const newState = await this.isWebSearchEnabled(frame);
      if (newState !== enabled) {
        // State didn't change - this might indicate a UI issue
        console.warn(
          `Web search toggle may not have changed. Expected: ${enabled}, Got: ${newState}`,
        );
      }
    }
  }

  // ============================================================================
  // Agent Mode (M-ChatGPT-8)
  // ============================================================================

  /**
   * Check if Agent Mode is currently enabled.
   *
   * The Agent Mode toggle button uses aria-pressed to indicate its state:
   * - aria-pressed="true" means Agent Mode is enabled
   * - aria-pressed="false" means Agent Mode is disabled
   *
   * This is a Plus/Pro feature and may not be available on all accounts.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns True if Agent Mode is enabled, false otherwise (including if toggle not found)
   */
  async isAgentModeEnabled(frame: Frame): Promise<boolean> {
    // Find the agent toggle button using the feature selector
    const agentToggle = await frame.$(chatGptFeatureSelectors.agentToggle);

    if (!agentToggle) {
      // Toggle not found - Agent Mode is not available/enabled
      return false;
    }

    // Check aria-pressed attribute (primary method)
    const ariaPressed = await agentToggle.getAttribute('aria-pressed');
    if (ariaPressed !== null) {
      return ariaPressed === 'true';
    }

    // Fallback: check for active CSS class
    const classList = await agentToggle.evaluate(el => Array.from(el.classList));
    const activeClasses = ['active', 'enabled', 'selected', 'toggled', 'on'];
    return activeClasses.some(cls => classList.includes(cls));
  }

  /**
   * Enable or disable Agent Mode for autonomous task execution.
   *
   * Agent Mode allows ChatGPT to execute tasks autonomously, potentially including:
   * - Running code in a sandbox
   * - Browsing the web
   * - Managing files
   *
   * This is a Plus/Pro feature. If the toggle is not available, this method will throw.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param enabled - True to enable Agent Mode, false to disable
   * @throws ChatError with code 'ElementNotFound' if agent toggle is not found (feature not available)
   */
  async setAgentMode(frame: Frame, enabled: boolean): Promise<void> {
    // Step 1: Find the agent toggle button
    const agentToggle = await frame.$(chatGptFeatureSelectors.agentToggle);

    if (!agentToggle) {
      throw ChatError.elementNotFound('Agent toggle button', chatGptFeatureSelectors.agentToggle);
    }

    // Step 2: Check current state
    const currentlyEnabled = await this.isAgentModeEnabled(frame);

    // Step 3: Click if state differs from desired
    if (currentlyEnabled !== enabled) {
      await agentToggle.click();

      // Wait a brief moment for the toggle state to update
      await frame.page()?.waitForTimeout(100);

      // Verify the toggle state changed
      const newState = await this.isAgentModeEnabled(frame);
      if (newState !== enabled) {
        // State didn't change - this might indicate a UI issue
        console.warn(
          `Agent Mode toggle may not have changed. Expected: ${enabled}, Got: ${newState}`,
        );
      }
    }
  }

  // ============================================================================
  // Deep Research Mode (M-ChatGPT-9)
  // ============================================================================

  /**
   * Check if Deep Research mode is currently enabled.
   *
   * The Research toggle button uses aria-pressed to indicate its state:
   * - aria-pressed="true" means Deep Research is enabled
   * - aria-pressed="false" means Deep Research is disabled
   *
   * This is a Plus/Pro feature and may not be available on all accounts.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns True if Deep Research is enabled, false otherwise (including if toggle not found)
   */
  async isDeepResearchEnabled(frame: Frame): Promise<boolean> {
    // Find the research toggle button using the feature selector
    const researchToggle = await frame.$(chatGptFeatureSelectors.researchToggle);

    if (!researchToggle) {
      // Toggle not found - Deep Research is not available/enabled
      return false;
    }

    // Check aria-pressed attribute (primary method)
    const ariaPressed = await researchToggle.getAttribute('aria-pressed');
    if (ariaPressed !== null) {
      return ariaPressed === 'true';
    }

    // Fallback: check for active CSS class
    const classList = await researchToggle.evaluate(el => Array.from(el.classList));
    const activeClasses = ['active', 'enabled', 'selected', 'toggled', 'on'];
    return activeClasses.some(cls => classList.includes(cls));
  }

  /**
   * Enable or disable Deep Research mode.
   *
   * Deep Research mode triggers comprehensive multi-step research for complex queries,
   * including:
   * - Creating a research plan with multiple steps
   * - Searching multiple sources
   * - Synthesizing information from various sources
   *
   * This is a Plus/Pro feature. If the toggle is not available, this method will throw.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param enabled - True to enable Deep Research, false to disable
   * @throws ChatError with code 'ElementNotFound' if research toggle is not found (feature not available)
   */
  async setDeepResearch(frame: Frame, enabled: boolean): Promise<void> {
    const page = frame.page();
    const researchToggle = await frame.$(chatGptFeatureSelectors.researchToggle);

    // Strategy 0 (direct toggle): Some ChatGPT layouts expose Deep Research as
    // a dedicated composer toggle button with aria-pressed state.
    if (researchToggle && (await researchToggle.isVisible())) {
      const currentlyEnabled = await this.isDeepResearchEnabled(frame);
      if (currentlyEnabled !== enabled) {
        await researchToggle.click();
        await page.waitForTimeout(200);
      }
      return;
    }

    if (!enabled) {
      return;
    }

    // Strategy 1 (current UI, 2026-03): Click the composer-btn button
    // (aria-label="Add files and more") in the prompt area, then select
    // "Deep research" from the popup menu.
    const composerBtn = await frame.$(
      'button.composer-btn[aria-label="Add files and more"], button[aria-label="Add files and more"]',
    );
    if (composerBtn && (await composerBtn.isVisible())) {
      await composerBtn.click();
      await page.waitForTimeout(1000);

      // The popup is a .popover container with __menu-item children.
      // Find "Deep research" inside the popover, not in the sidebar.
      const found = await frame.evaluate(() => {
        const popover = document.querySelector(
          '.popover[data-state="open"], [data-radix-popper-content-wrapper] .popover',
        );
        if (!popover) return false;
        const items = popover.querySelectorAll('.__menu-item, [class*="menu-item"]');
        for (const item of items) {
          if (item.textContent?.trim().toLowerCase().startsWith('deep research')) {
            (item as HTMLElement).click();
            return true;
          }
        }
        return false;
      });

      if (found) {
        await page.waitForTimeout(500);
        return;
      }

      // Close popup if we didn't find it
      await page.keyboard.press('Escape');
    }

    // Strategy 2 (older UI): Open model selector dropdown and look for
    // a "Pro" option with "research" in its context.
    const modelButton = await frame.$(chatGptFeatureSelectors.modelSelectorButton);
    if (modelButton) {
      await modelButton.click();
      await page.waitForTimeout(1000);

      const found = await frame.evaluate(() => {
        const options = document.querySelectorAll(
          '[role="option"], [role="menuitem"], [role="menuitemradio"]',
        );
        for (const opt of options) {
          const text = opt.textContent?.toLowerCase() || '';
          if (
            text.includes('deep research') ||
            (text.includes('pro') && text.includes('research'))
          ) {
            (opt as HTMLElement).click();
            return true;
          }
        }
        return false;
      });

      if (found) {
        await page.waitForTimeout(500);
        return;
      }

      await page.keyboard.press('Escape');
    }

    throw ChatError.elementNotFound(
      'Research toggle button',
      'Could not find Deep Research in composer menu or model selector',
    );
  }

  /**
   * Start a Deep Research session with the given query.
   *
   * This method:
   * 1. Enables Deep Research mode if not already enabled
   * 2. Submits the research query
   * 3. Yields research-specific events during the research process:
   *    - 'research_plan_created': When the research plan is created with steps
   *    - 'research_step_update': When a research step status changes
   *    - 'research_source': When a source is found during research
   *    - Standard streaming events (started, text_delta, completed)
   *
   * Note: This is a Plus/Pro feature. The method will attempt to enable Deep Research
   * mode, which may fail if the feature is not available on the account.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param query - The research query to investigate
   * @param options - Optional research configuration (maxDurationMs, maxSources)
   * @yields ChatStreamEvent objects including research-specific events
   * @throws ChatError with code 'ElementNotFound' if research toggle is not found
   */
  async *startDeepResearch(
    frame: Frame,
    query: string,
    options?: DeepResearchOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    // Step 1: Enable Deep Research mode
    await this.setDeepResearch(frame, true);

    // Step 2: Set up the timeout from options
    const timeout = options?.maxDurationMs ?? 300000; // Default 5 minutes for research

    // Step 3: Submit the query and yield events
    // The submitPrompt method handles the actual submission and streaming
    // For now, we yield the events from the standard submission
    // In a full implementation, we would also monitor for research-specific UI elements
    // and yield additional research events

    // Yield a mock research plan event (in real implementation, this would be extracted from the UI)
    // The actual ChatGPT UI shows a research plan with numbered steps
    const researchPlanEvent: ChatStreamEvent = {
      event: 'research_plan_created',
      steps: [
        { index: 0, description: 'Initial search', query },
        { index: 1, description: 'Analyzing sources' },
        { index: 2, description: 'Synthesizing findings' },
      ],
      estimatedDurationMs: timeout,
    };
    yield researchPlanEvent;

    // Delegate to the standard submitPrompt for the actual streaming
    // This ensures we get all the standard events (started, text_delta, completed)
    for await (const event of this.submitPrompt(frame, query, { timeout, deepResearch: true })) {
      yield event;
    }
  }

  // ============================================================================
  // Chat Export (M-ChatGPT-10)
  // ============================================================================

  /**
   * Check if the chat export feature is available.
   *
   * This checks if the export button can be found on the Data Controls settings page.
   * The actual export sends an email with the chat data, so this method only verifies
   * that the feature is accessible.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns True if the export button is found, false otherwise
   */
  async isExportAvailable(frame: Frame): Promise<boolean> {
    // Check for export button using various selectors that might match
    const exportButton = await frame.$('button:has-text("Export")');
    return exportButton !== null;
  }

  /**
   * Export a chat conversation.
   *
   * Note: ChatGPT's export functionality works via email - clicking the export button
   * triggers an email to the user's registered email address containing their chat data.
   * This method navigates to the export settings page and verifies the export button exists,
   * but does NOT actually click it to avoid sending unsolicited emails.
   *
   * For actual exports, users should manually trigger the export through the UI.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param _chatId - The chat ID (unused, ChatGPT exports all chats)
   * @param _format - The export format (unused, ChatGPT uses its own format)
   * @returns A stub ExportedChat indicating the export is available but not triggered
   * @throws ChatError with code 'ElementNotFound' if export button is not found
   */
  async exportChat(frame: Frame, _chatId: string, _format: ExportFormat): Promise<ExportedChat> {
    // Step 1: Navigate to the Data Controls settings page
    // This is where the export functionality lives in ChatGPT
    const currentUrl = frame.url();
    const isOnSettingsPage = currentUrl.includes('/settings/DataControls');

    if (!isOnSettingsPage) {
      // Navigate to the Data Controls page
      // Construct the settings URL based on the current page's origin
      let settingsUrl: string;
      if (currentUrl.includes('chatgpt.com')) {
        settingsUrl = 'https://chatgpt.com/settings/DataControls';
      } else {
        // For mock server testing, construct absolute URL from the current URL's origin
        try {
          const parsedUrl = new URL(currentUrl);
          settingsUrl = `${parsedUrl.origin}/settings/DataControls`;
        } catch {
          // Fallback: assume chatgpt.com
          settingsUrl = 'https://chatgpt.com/settings/DataControls';
        }
      }

      await frame.goto(settingsUrl, { waitUntil: 'domcontentloaded' });
    }

    // Step 2: Wait for the export button to be visible
    try {
      await frame.waitForSelector('button:has-text("Export")', {
        state: 'visible',
        timeout: 10000,
      });
    } catch {
      throw ChatError.elementNotFound('Export button', 'button:has-text("Export")');
    }

    // Step 3: Verify the export button exists (don't actually click it)
    const exportButton = await frame.$('button:has-text("Export")');
    if (!exportButton) {
      throw ChatError.elementNotFound('Export button', 'button:has-text("Export")');
    }

    // Return a stub indicating the export is available
    // The actual export would be triggered by clicking the button, which sends an email
    // We don't do that here to avoid side effects
    return {
      format: { type: 'json' },
      content: JSON.stringify({
        status: 'export_available',
        message:
          'ChatGPT export is available. Clicking the export button will send an email with your chat data.',
        instructions: 'To export, manually click the Export button in the ChatGPT UI.',
      }),
      filename: 'chatgpt-export-stub.json',
    };
  }
}

// Re-export selectors for direct access
export {
  chatGptSelectors,
  chatGptAuthSelectors,
  chatGptHistorySelectors,
  chatGptFeatureSelectors,
} from './selectors.js';

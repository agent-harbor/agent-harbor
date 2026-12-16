/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * xAI Grok adapter for browser automation.
 * Implements the ChatServiceAdapter interface for the Grok web interface.
 *
 * Supported features:
 * - Login verification (X/Twitter Account)
 * - Model selection (Auto, Grok 2, Grok 3, Grok 4)
 * - Think Mode (extended reasoning)
 * - DeepSearch (comprehensive web search)
 * - File upload
 * - Voice input
 * - Chat history management
 * - Real-time X/Twitter data integration
 *
 * Premium features:
 * - Grok Imagine (image/video generation)
 * - Code execution (Grok Studio)
 *
 * Key differences from ChatGPT/Claude/Gemini:
 * - X (Twitter) authentication via profile image detection
 * - Think Mode for extended reasoning (similar to Claude's extended thinking)
 * - DeepSearch for comprehensive web search with citations
 * - Real-time X/Twitter data integration
 * - Grok Imagine for image/video generation (Premium)
 * - URL structure: /chat/{id} for conversations, /imagine for image generation
 *
 * @see ../docs/Grok.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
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
  type CapabilityNotice,
  type ListChatsOptions,
  type ChatSummary,
  type LoginStatus,
  type VerifyLoginOptions,
} from '../types.js';
import {
  grokSelectors,
  grokAuthSelectors,
  grokHistorySelectors,
  grokModelSelectors,
  grokThinkingSelectors,
  grokDeepsearchSelectors,
  grokModelMenuSelectors,
  GROK_ANSWER_BODY_SELECTOR,
  grokImagineSelectors,
  grokFeatureSelectors,
} from './selectors.js';
import { ChatError } from '../errors.js';
import { describeComposerState } from '../composer-state.js';
import { voiceModeControlsFor } from '../../voice/providers.js';
import {
  PageVoiceSession,
  type VoiceModeControls,
  type WebVoiceSessionAdapter,
  type WebVoiceSessionOptions,
} from '../../voice/web-voice-session.js';

/**
 * Options for Grok image generation.
 */
export interface GrokImageOptions {
  /** Number of images to generate (default: 1) */
  count?: number;
  /** Style for the generated image */
  style?: string;
  /** Aspect ratio for the generated image (e.g., "1:1", "16:9", "9:16") */
  aspectRatio?: string;
}

/**
 * Information about a generated image.
 */
export interface GeneratedImage {
  /** URL of the generated image */
  url: string;
  /** Original prompt used for generation */
  prompt: string;
  /** Revised prompt if the model modified it */
  revisedPrompt?: string;
}

/**
 * Grok-specific service interface extending the base adapter.
 * Provides methods for Think Mode, DeepSearch, Grok Imagine, and real-time X data.
 */
export interface GrokService {
  /** Enable Think Mode for extended reasoning */
  setThinkMode(frame: Frame, enabled: boolean): Promise<void>;

  /** Check if Think Mode is currently enabled */
  isThinkModeEnabled(frame: Frame): Promise<boolean>;

  /** Enable DeepSearch for comprehensive web search */
  setDeepsearch(frame: Frame, enabled: boolean): Promise<void>;

  /** Check if DeepSearch is currently enabled */
  isDeepsearchEnabled(frame: Frame): Promise<boolean>;

  /** Get thinking content from last response */
  getThinkingContent(frame: Frame): Promise<string | null>;

  /** Navigate to Imagine interface for image/video generation */
  openImagine(frame: Frame): Promise<void>;

  /** Generate image with Grok Imagine (Premium feature) */
  generateImage(
    frame: Frame,
    prompt: string,
    options?: GrokImageOptions,
  ): Promise<GeneratedImage[]>;

  /** Enable or disable real-time X/Twitter data in responses */
  setRealtimeData(frame: Frame, enabled: boolean): Promise<void>;

  /** Check if real-time X data is currently enabled */
  isRealtimeDataEnabled(frame: Frame): Promise<boolean>;
}

/**
 * xAI Grok adapter for browser automation.
 * Extends ChatServiceAdapter to provide Grok-specific functionality.
 *
 * This adapter automates the Grok web interface at https://grok.com
 * for prompt submission, response streaming, and conversation management.
 */
export class GrokAdapter extends ChatServiceAdapter implements GrokService, WebVoiceSessionAdapter {
  /** Unique service identifier */
  readonly serviceId = 'grok';

  /** Human-readable service name */
  readonly displayName = 'Grok';

  /** Primary URL for the Grok web interface */
  readonly primaryUrl = 'https://grok.com';

  /** Grok conversations live at `/chat/{id}` or `/c/{id}`. */
  protected conversationUrlSegment(): string {
    return 'chat';
  }

  override conversationIdFromUrl(url: string): string | undefined {
    const match = url.match(/\/(?:chat|c)\/([^/?#]+)/);
    return match ? match[1] : undefined;
  }

  /**
   * Features supported by Grok on free tier.
   * Additional features (CodeExecution, ImageGeneration, VideoGeneration)
   * are available on Premium tier and detected dynamically.
   */
  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.ExtendedThinking, // Think Mode - free
    ChatFeature.DeepResearch, // DeepSearch - free
    ChatFeature.WebSearch, // Integrated via real-time X data
    ChatFeature.FileUpload,
    ChatFeature.VoiceInput,
    ChatFeature.ModelSelection,
    ChatFeature.ChatHistory,
  ]);

  /**
   * Check if a specific feature is supported.
   *
   * @param feature - The feature to check
   * @returns True if the feature is supported
   */
  supports(feature: ChatFeature): boolean {
    return GrokAdapter.SUPPORTED_FEATURES.has(feature);
  }

  /**
   * Get all supported features.
   *
   * @returns Set of supported features
   */
  supportedFeatures(): Set<ChatFeature> {
    return new Set(GrokAdapter.SUPPORTED_FEATURES);
  }

  /**
   * Get available models on Grok.
   * Returns models available to users; Grok 4 requires Premium.
   *
   * @returns Array of available models
   */
  availableModels(): ModelInfo[] {
    return [
      {
        id: 'auto',
        displayName: 'Auto',
        description: 'Automatically selects the best model for your query',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'grok-2',
        displayName: 'Grok 2',
        description: 'Balanced performance and speed',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'grok-3',
        displayName: 'Grok 3',
        description: 'Enhanced capabilities',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'grok-4',
        displayName: 'Grok 4',
        description: 'Most capable model with extended thinking',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: true,
      },
    ];
  }

  // ============================================================================
  // Selectors
  // ============================================================================

  inputSelector(): Selector {
    return grokSelectors.input;
  }

  submitSelector(): Selector {
    return grokSelectors.submit;
  }

  stopSelector(): Selector | null {
    return grokSelectors.stop;
  }

  responseContainerSelector(): Selector {
    return grokSelectors.responseContainer;
  }

  // ==========================================================================
  // Voice mode (WebVoiceSessionAdapter, specs/Voice-Backend-System.md)
  // ==========================================================================

  /**
   * How to drive this service's web voice mode. The selectors are not yet
   * verified on a logged-in UI (`verification`); run `probeVoiceMode` first.
   */
  voiceModeControls(): VoiceModeControls {
    return voiceModeControlsFor(this.serviceId);
  }

  /**
   * Start a voice conversation on `frame` by clicking the voice-mode control.
   * The browser must have been started by `launchVoiceBrowser` (fake
   * microphone, muted output, audio tap installed before the page loaded).
   */
  startVoiceSession(frame: Frame, options?: WebVoiceSessionOptions): Promise<PageVoiceSession> {
    return PageVoiceSession.start(frame, this.voiceModeControls(), options);
  }

  messageSelector(role: MessageRole): Selector {
    switch (role) {
      case MessageRole.User:
        return grokSelectors.userMessage;
      case MessageRole.Assistant:
        return grokSelectors.assistantMessage;
      case MessageRole.System:
        return grokSelectors.systemMessage;
    }
  }

  streamingIndicatorSelector(): Selector | null {
    return grokSelectors.streamingIndicator;
  }

  sidebarSelector(): Selector {
    return grokHistorySelectors.sidebar;
  }

  chatItemSelector(): Selector {
    return grokHistorySelectors.chatItem;
  }

  newChatSelector(): Selector {
    return grokHistorySelectors.newChat;
  }

  // ============================================================================
  // Authentication (M-Grok-0)
  // ============================================================================

  /**
   * Verify the login status for Grok.
   * Checks for X (Twitter) authentication indicators (profile image) or
   * logged-out indicators (sign-in links).
   *
   * With `options.readOnly` the Terms of Service update gate (`/tos-gate`)
   * is not answered: the page is reported as `unknown` with gate
   * `terms_gate` (types.ts `VerifyLoginOptions`).
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param options - `readOnly`: click nothing
   * @returns Login status indicating authenticated, not_authenticated, or unknown
   */
  async verifyLogin(frame: Frame, options?: VerifyLoginOptions): Promise<LoginStatus> {
    const currentUrl = typeof frame.url === 'function' ? frame.url() : '';

    if (currentUrl.includes('/tos-gate') && options?.readOnly) {
      return { status: 'unknown', gate: 'terms_gate' };
    }
    // Dismiss Grok's Terms of Service update gate (/tos-gate) when present
    if (currentUrl.includes('/tos-gate') && typeof frame.evaluate === 'function') {
      await frame
        .evaluate(() => {
          const btn = Array.from(document.querySelectorAll('button')).find(
            b => (b.textContent || '').trim() === 'Got it',
          );
          if (btn) {
            btn.click();
          }
        })
        .catch(() => undefined);
      await new Promise(resolve => setTimeout(resolve, 1500));
    }

    // Logged-out indicators first on grok.com (a sign-in link is the stronger
    // signal; `button[aria-label*="Account"]` alone also matches a "Create
    // account" control). On x.com the signed-out X chrome is checked only after
    // the grok.com pivot below, which may find a standalone grok.com session.
    if (!currentUrl.includes('x.com') && (await this.hasLoggedOutIndicator(frame))) {
      return { status: 'not_authenticated' };
    }

    // Check for logged-in indicators (X profile image or Grok account menu)
    for (const selector of grokAuthSelectors.loggedIn) {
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

    // If the session opened at x.com/i/grok without X authentication, check
    // whether the profile has standalone grok.com session cookies (`sso`).
    // If so, pivot the frame to https://grok.com and re-check there.
    if (
      currentUrl.includes('x.com') &&
      typeof frame.goto === 'function' &&
      typeof frame.page === 'function'
    ) {
      try {
        const context = frame.page()?.context?.();
        const cookies = context ? await context.cookies('https://grok.com') : [];
        const hasGrokSession = cookies.some(c => c.name === 'sso' && Boolean(c.value));
        if (hasGrokSession) {
          await frame.goto('https://grok.com', { waitUntil: 'domcontentloaded' });
          await new Promise(resolve => setTimeout(resolve, 2000));
          return this.verifyLogin(frame, options);
        }
      } catch {
        // Ignore fallback navigation errors
      }
    }

    // Check for logged-out indicators
    if (await this.hasLoggedOutIndicator(frame)) {
      return { status: 'not_authenticated' };
    }

    // Neither logged-in nor logged-out indicators found
    return { status: 'unknown' };
  }

  /** Whether the page shows any of Grok's signed-out markers. */
  private async hasLoggedOutIndicator(frame: Frame): Promise<boolean> {
    for (const selector of grokAuthSelectors.loggedOut) {
      try {
        if (await frame.$(selector)) {
          return true;
        }
      } catch {
        // Selector might fail, continue checking
        continue;
      }
    }
    return false;
  }

  /**
   * Attempt to extract the username from the X or Grok profile area.
   * This is a best-effort operation; returns undefined if username cannot be found.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @returns The username if found, undefined otherwise
   */
  private async extractUsername(frame: Frame): Promise<string | undefined> {
    try {
      // Try to find username in user avatar or account menu
      const userMenu = await frame.$('[data-testid="user-menu"]');
      if (userMenu) {
        const text = await userMenu.textContent();
        if (text && text.trim()) {
          return text.trim();
        }
      }

      // Try to get from aria-label of account button
      const accountButton = await frame.$('button[aria-label*="Account"]');
      if (accountButton) {
        const label = await accountButton.getAttribute('aria-label');
        if (label) {
          // Extract name from patterns like "Account: @username" or "Account menu, Name"
          const match = label.match(/@(\w+)/) ?? label.match(/Account(?: menu)?[,:\s]+(.+)/i);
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
   *    - Yields 'thinking_delta' if Think Mode content is detected
   *    - Yields 'citation' events for DeepSearch sources
   * 6. Yields 'completed' when stop button disappears
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param prompt - The text prompt to submit
   * @param options - Optional submit options (timeout, features)
   * @yields ChatStreamEvent objects as the response streams
   */
  async *submitPrompt(
    frame: Frame,
    prompt: string,
    options?: SubmitOptions & { extraNotices?: CapabilityNotice[] },
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    const startTime = Date.now();
    const timeout = options?.timeout ?? 120000;

    // Step 0: the requested reasoning level, as a model choice (the
    // 2026-12-02 UI has no Think toggle). Never fatal; a fallback is reported.
    const notices: CapabilityNotice[] = [];
    if (options?.mode) {
      const notice = await this.selectGrokMode(frame, options.mode);
      if (notice) notices.push(notice);
    }
    if (options?.extraNotices) notices.push(...options.extraNotices);

    // Generate a unique observer ID for this streaming session
    const observerId = `grok_observer_${Date.now()}_${Math.random().toString(36).substring(2, 9)}`;

    const initialAssistantCount =
      typeof frame.evaluate === 'function'
        ? await frame
            .evaluate(
              (sel: string) =>
                Array.from(document.querySelectorAll(sel)).filter(
                  el => !el.closest('.bg-surface-user-bubble, [data-testid="user-message"]'),
                ).length,
              `${GROK_ANSWER_BODY_SELECTOR}, [data-message-role="assistant"]`,
            )
            .catch(() => 0)
        : 0;
    const isRealGrokHost =
      typeof frame.url === 'function' &&
      frame.url().includes('grok.com') &&
      (await frame
        .$('[data-testid="response-container"], #messages')
        .then(el => el === null)
        .catch(() => false));

    const countUserTurns = () =>
      frame
        .evaluate(() => document.querySelectorAll('[data-testid="user-message"]').length)
        .catch(() => 0);
    const baselineUserTurns = isRealGrokHost ? await countUserTurns() : 0;

    // Step 1: Type the prompt into the input field (contenteditable)
    await this.typeIntoInput(frame, prompt);

    // Step 2: Click the send button, fallback to pressing Enter
    if (isRealGrokHost) {
      const submitBtn = await frame
        .$('button[aria-label="Submit"], [data-testid="send-button"], button[type="submit"]')
        .catch(() => null);
      if (submitBtn) {
        await submitBtn.click().catch(async () => {
          await frame.page().keyboard.press('Enter');
        });
      } else {
        await frame.page().keyboard.press('Enter');
      }
    } else {
      try {
        await this.clickSubmit(frame);
      } catch {
        await frame.page().keyboard.press('Enter');
      }
    }

    // Step 3: Yield 'started' event
    const startedEvent: ChatStreamEvent = {
      event: 'started',
      timestamp: new Date(),
    };
    yield startedEvent;

    // Step 4: Set up MutationObserver on the response container
    const containerSelector =
      '[data-testid="response-container"], [data-testid="chat-transcript-scroller"], #messages, .conversation-main, [role="presentation"]';

    await this.setupStreamingObserver(frame, containerSelector, observerId);

    // Step 5: Poll for streaming events and yield events
    const pollStartTime = Date.now();
    let lastContent = '';
    let lastThinkingContent = '';
    let lastChangeTime = Date.now();
    let responseAppeared = false;

    // On grok.com the prompt must land (a new user turn) within a minute, or
    // waiting for a reply is a silent hang until the timeout.
    let submitLanded = !isRealGrokHost;
    const submitDeadline = Date.now() + 60000;

    // Loop while streaming is active, checking for new mutations
    while (Date.now() - startTime < timeout) {
      if (!submitLanded) {
        submitLanded = (await countUserTurns()) > baselineUserTurns;
        if (!submitLanded && Date.now() > submitDeadline) {
          await this.cleanupStreamingObserver(frame, observerId);
          throw ChatError.streamingError(
            `Grok did not accept the prompt within 60s (no new turn). Page state: ${await describeComposerState(frame)}`,
          );
        }
      }
      // Check if streaming has completed (stop button is gone)
      const isCurrentlyStreaming = await this.isStreaming(frame);

      // Poll for new events from the MutationObserver
      const pollResult = await this.pollStreamingObserver(frame, observerId);

      // On standalone grok.com, poll the assistant message DOM directly so
      // MutationObserver mutations from the user's prompt bubble do not get
      // mistaken for the assistant response.
      if (isRealGrokHost && typeof frame.evaluate === 'function') {
        pollResult.text.length = 0;
        const domText = await frame
          .evaluate(
            ({ minCount, sel }) => {
              const assistantNodes = Array.from(document.querySelectorAll(sel)).filter(
                el => !el.closest('.bg-surface-user-bubble, [data-testid="user-message"]'),
              ) as HTMLElement[];
              if (assistantNodes.length <= minCount) {
                return '';
              }
              const last = assistantNodes[assistantNodes.length - 1];
              return (last.innerText || last.textContent || '').trim();
            },
            { minCount: initialAssistantCount, sel: GROK_ANSWER_BODY_SELECTOR },
          )
          .catch(() => '');
        if (domText && domText !== prompt) {
          pollResult.text.push(domText);
        }
      }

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
          lastChangeTime = Date.now();
          responseAppeared = true;
        }
      }

      // Process thinking content (if Think Mode is enabled)
      for (const thinking of pollResult.thinking) {
        if (thinking && thinking !== lastThinkingContent) {
          let delta = thinking;
          if (thinking.startsWith(lastThinkingContent)) {
            delta = thinking.substring(lastThinkingContent.length);
          }

          if (delta.trim()) {
            const thinkingEvent: ChatStreamEvent = {
              event: 'thinking_delta',
              content: delta,
              summarized: false,
            };
            yield thinkingEvent;
          }

          lastThinkingContent = thinking;
        }
      }

      // Process citation events (from DeepSearch)
      for (const citation of pollResult.citations) {
        const citationEvent: ChatStreamEvent = {
          event: 'citation',
          index: citation.index,
          url: citation.url,
          title: citation.title,
          snippet: citation.snippet,
        };
        yield citationEvent;
      }

      // If streaming has stopped, do one final poll and exit (waiting for response on real grok.com)
      if (!isCurrentlyStreaming) {
        if (isRealGrokHost) {
          const settled = responseAppeared && Date.now() - lastChangeTime > 1500;
          const timedOutWaiting = !responseAppeared && Date.now() - pollStartTime > 30000;
          if (!settled && !timedOutWaiting) {
            await new Promise(resolve =>
              setTimeout(resolve, GrokAdapter.STREAMING_POLL_INTERVAL_MS),
            );
            continue;
          }
          break;
        }
        const finalPoll = await this.pollStreamingObserver(frame, observerId);
        // On grok.com the observer also sees the user's own bubble; only the
        // DOM read above is trusted there.
        for (const text of isRealGrokHost ? [] : finalPoll.text) {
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
      await new Promise(resolve => setTimeout(resolve, GrokAdapter.STREAMING_POLL_INTERVAL_MS));
    }

    // Clean up the observer
    await this.cleanupStreamingObserver(frame, observerId);

    // Calculate duration
    const durationMs = Date.now() - startTime;

    // Step 6: Yield 'completed' event
    const completedEvent: ChatStreamEvent = {
      event: 'completed',
      durationMs,
      ...(lastContent ? { content: lastContent } : {}),
      ...(notices.length > 0 ? { notices } : {}),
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
        const win = window as unknown as { __grokObserverStore?: ObserverStore };
        if (!win.__grokObserverStore) {
          win.__grokObserverStore = {};
        }
        const store = win.__grokObserverStore;

        // Find the container to observe
        const container = document.querySelector(selector);
        if (!container) {
          store[id] = { text: [], thinking: [], citations: [] };
          store[`${id}_stop`] = () => {};
          return;
        }

        // Arrays to collect events
        const events = {
          text: [] as string[],
          thinking: [] as string[],
          citations: [] as Array<{
            index: number;
            url: string;
            title?: string;
            snippet?: string;
          }>,
        };
        store[id] = events;

        // Track citation indices
        let citationIndex = 0;

        // Create the MutationObserver
        const observer = new MutationObserver(mutations => {
          for (const mutation of mutations) {
            if (mutation.type === 'childList') {
              for (const node of mutation.addedNodes) {
                if (node.nodeType === Node.ELEMENT_NODE) {
                  const element = node as Element;

                  // Check for assistant message
                  if (element.getAttribute('data-message-role') === 'assistant') {
                    const text = element.textContent || '';
                    if (text) {
                      events.text.push(text);
                    }
                  }

                  // Check if it contains an assistant message
                  const assistantMsg = element.querySelector?.('[data-message-role="assistant"]');
                  if (assistantMsg) {
                    const text = assistantMsg.textContent || '';
                    if (text) {
                      events.text.push(text);
                    }
                  }

                  // Check for thinking content (Think Mode)
                  const thinkingEl = element.querySelector?.('[data-testid="thinking-content"]');
                  if (thinkingEl) {
                    const text = thinkingEl.textContent || '';
                    if (text) {
                      events.thinking.push(text);
                    }
                  }

                  // Check for citations (DeepSearch)
                  const citationEl = element.querySelector?.('[data-testid="citation-link"]');
                  if (citationEl) {
                    const url = citationEl.getAttribute('href') || '';
                    const title = citationEl.textContent || undefined;
                    if (url) {
                      events.citations.push({
                        index: citationIndex++,
                        url,
                        title,
                      });
                    }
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
   * @returns Poll result with text, thinking, and citation events
   */
  private async pollStreamingObserver(
    frame: Frame,
    observerId: string,
  ): Promise<{
    text: string[];
    thinking: string[];
    citations: Array<{ index: number; url: string; title?: string; snippet?: string }>;
  }> {
    const result = await frame.evaluate(id => {
      type ObserverStore = Record<string, unknown>;
      const win = window as unknown as { __grokObserverStore?: ObserverStore };
      const store = win.__grokObserverStore;
      if (!store) {
        return { text: [], thinking: [], citations: [] };
      }
      const events = store[id] as
        | {
            text: string[];
            thinking: string[];
            citations: Array<{ index: number; url: string; title?: string; snippet?: string }>;
          }
        | undefined;
      if (!events) {
        return { text: [], thinking: [], citations: [] };
      }
      // Copy and clear the arrays
      const copyResult = {
        text: [...events.text],
        thinking: [...events.thinking],
        citations: [...events.citations],
      };
      events.text.length = 0;
      events.thinking.length = 0;
      events.citations.length = 0;
      return copyResult;
    }, observerId);

    return result;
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
      const win = window as unknown as { __grokObserverStore?: ObserverStore };
      const store = win.__grokObserverStore;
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
   * @param frame - The Playwright Frame containing the Grok UI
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
   * @param frame - The Playwright Frame containing the Grok UI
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
   * @param frame - The Playwright Frame containing the Grok UI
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

    if (messages.length > 0) {
      return messages;
    }

    // Fallback for current grok.com UI where message bubbles use `.message-bubble`,
    // `.bg-surface-user-bubble`, and `.response-content-markdown`.
    const fallbackTurns = await frame
      .evaluate(() => {
        const bubbles = Array.from(
          document.querySelectorAll(
            '.message-bubble, [data-testid="user-message"], [data-testid="assistant-message"], .response-content-markdown',
          ),
        ) as HTMLElement[];
        const topBubbles = bubbles.filter(
          el => !bubbles.some(other => other !== el && other.contains(el)),
        );
        const out: { role: 'user' | 'assistant'; content: string }[] = [];
        for (const el of topBubbles) {
          const cls = el.className || '';
          const testId = el.getAttribute('data-testid') || '';
          const isUser =
            cls.includes('bg-surface-user-bubble') ||
            testId.includes('user') ||
            !!el.closest('.bg-surface-user-bubble, [data-testid="user-message"]');
          const md = el.querySelector('.response-content-markdown') || el;
          const content = (md.textContent || '').trim();
          if (!content) continue;
          out.push({
            role: isUser ? 'user' : 'assistant',
            content,
          });
        }
        return out;
      })
      .catch(() => [] as { role: 'user' | 'assistant'; content: string }[]);

    for (const turn of fallbackTurns) {
      messages.push({
        role: turn.role === 'user' ? MessageRole.User : MessageRole.Assistant,
        content: turn.content,
      });
    }

    return messages;
  }

  // ============================================================================
  // Chat History (M-Grok-1, M-Grok-2, M-Grok-3)
  // ============================================================================

  /**
   * List available chat sessions from the sidebar.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param options - Optional listing options (limit, etc.)
   * @returns Array of ChatSummary objects representing available chats
   */
  async listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    // Scrape the sidebar's `/chat/{id}` anchors via the shared base helper (which
    // extracts ids through `conversationIdFromUrl` and applies dedup + limit).
    return this.listChatsFromSidebar(frame, options);
  }

  /**
   * Enumerate Grok conversations via `/rest/app-chat/conversations` pagination
   * combined with sidebar anchor scraping.
   */
  override async listThreads(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    const targetLimit = options?.limit && options.limit > 0 ? options.limit : 2000;
    const apiItems = await frame
      .evaluate(async (maxItems: number) => {
        const out: { id: string; title?: string; url?: string }[] = [];
        const seen = new Set<string>();
        try {
          let pageToken: string | undefined;
          for (let page = 0; page < 25 && out.length < maxItems; page++) {
            const url = pageToken
              ? `/rest/app-chat/conversations?pageSize=100&pageToken=${encodeURIComponent(pageToken)}`
              : '/rest/app-chat/conversations?pageSize=100';
            const resp = await fetch(url, {
              credentials: 'include',
              headers: { Accept: 'application/json' },
            });
            if (!resp.ok) break;
            const data = (await resp.json()) as {
              conversations?: Array<{
                conversationId?: string;
                id?: string;
                title?: string;
              }>;
              nextPageToken?: string;
            };
            const list = Array.isArray(data?.conversations) ? data.conversations : [];
            if (list.length === 0) break;
            for (const c of list) {
              const id = c?.conversationId || c?.id;
              if (!id || seen.has(id)) continue;
              seen.add(id);
              out.push({
                id,
                title: (c.title || '').trim() || undefined,
                url: `https://grok.com/chat/${id}`,
              });
            }
            if (!data?.nextPageToken) break;
            pageToken = data.nextPageToken;
          }
        } catch {
          /* fall through to DOM */
        }
        return out;
      }, targetLimit)
      .catch(() => [] as { id: string; title?: string; url?: string }[]);

    const domItems = await super.listThreads(frame, undefined).catch(() => [] as ChatSummary[]);
    return this.finalizeThreadSummaries([...apiItems, ...domItems], options);
  }

  /**
   * Load a specific chat by ID.
   *
   * @param frame - The Playwright Frame to navigate
   * @param chatId - The unique identifier for the chat to load
   * @returns A ChatSession containing the loaded messages
   */
  async loadChat(frame: Frame, chatId: string): Promise<ChatSession> {
    // Grok uses /chat/{id} URL structure
    // Resolve relative to current URL to work with mock server
    const startingUrl = frame.url();
    let chatUrl: string;

    if (startingUrl && startingUrl !== 'about:blank') {
      try {
        const baseUrl = new URL(startingUrl);
        chatUrl = new URL(`/chat/${chatId}`, baseUrl.origin).toString();
      } catch {
        // Fall back to relative URL
        chatUrl = `/chat/${chatId}`;
      }
    } else {
      // Default to production Grok URL
      chatUrl = `https://grok.com/chat/${chatId}`;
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
      if (pageTitle && !pageTitle.includes('Grok')) {
        title = pageTitle.replace(' | Grok', '').trim();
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
   * @param frame - The Playwright Frame containing the Grok UI
   * @returns A new ChatSession with no messages
   */
  async newChat(frame: Frame): Promise<ChatSession> {
    // Try to click the new chat button or navigate directly
    const newChatSelectorObj = this.newChatSelector() as SelectorBuilder;

    try {
      const newChatButton = await newChatSelectorObj.waitOn(frame, { timeout: 5000 });
      await newChatButton.click();
    } catch {
      // Fallback: navigate directly to /
      const currentUrl = frame.url();
      let newChatUrl: string;

      if (currentUrl && currentUrl !== 'about:blank') {
        try {
          const baseUrl = new URL(currentUrl);
          newChatUrl = new URL('/', baseUrl.origin).toString();
        } catch {
          newChatUrl = '/';
        }
      } else {
        newChatUrl = 'https://grok.com/';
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
  // Model Selection (M-Grok-6)
  // ============================================================================

  /**
   * Get the currently selected model.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @returns Model ID or null if unknown
   */
  async currentModel(frame: Frame): Promise<string | null> {
    const modelButton = await frame.$(grokModelSelectors.modelButton);
    if (!modelButton) {
      return null;
    }

    const dataModel = await modelButton.getAttribute('data-current-model');
    if (dataModel) {
      return dataModel;
    }

    const textContent = await modelButton.textContent();
    if (!textContent) {
      return null;
    }

    const text = textContent.trim().toLowerCase();

    if (text.includes('auto')) return 'auto';
    if (text.includes('grok 4') || text.includes('grok-4')) return 'grok-4';
    if (text.includes('grok 3') || text.includes('grok-3')) return 'grok-3';
    if (text.includes('grok 2') || text.includes('grok-2')) return 'grok-2';

    return null;
  }

  /**
   * Select a specific model.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param modelId - ID of the model to select (auto, grok-2, grok-3, grok-4)
   */
  async selectModel(frame: Frame, modelId: string): Promise<void> {
    const validModels = this.availableModels();
    const targetModel = validModels.find(m => m.id === modelId);
    if (!targetModel) {
      throw new ChatError(
        'ServiceError',
        `Invalid model ID: ${modelId}. Valid models: ${validModels.map(m => m.id).join(', ')}`,
        { modelId, validModels: validModels.map(m => m.id) },
      );
    }

    // Click the model selector to open dropdown
    const modelButton = await frame.$(grokModelSelectors.modelButton);
    if (!modelButton) {
      throw ChatError.elementNotFound('Model selector button', grokModelSelectors.modelButton);
    }

    await modelButton.click();

    // Wait for and click the model option
    const modelOptionSelector = `[data-testid="model-option-${modelId}"]`;
    try {
      await frame.waitForSelector(modelOptionSelector, {
        state: 'visible',
        timeout: 5000,
      });
    } catch {
      const page = frame.page();
      if (page) {
        await page.keyboard.press('Escape');
      }
      throw ChatError.elementNotFound(`Model option for ${modelId}`, modelOptionSelector);
    }

    const modelOption = await frame.$(modelOptionSelector);
    if (!modelOption) {
      const page = frame.page();
      if (page) {
        await page.keyboard.press('Escape');
      }
      throw ChatError.elementNotFound(`Model option for ${modelId}`, modelOptionSelector);
    }

    await modelOption.click();

    // Wait for dropdown to close
    try {
      await frame.waitForSelector(modelOptionSelector, {
        state: 'hidden',
        timeout: 5000,
      });
    } catch {
      console.warn('Model selection dropdown may not have closed properly');
    }
  }

  // ============================================================================
  // Think Mode (M-Grok-7)
  // ============================================================================

  /**
   * Check if Think Mode is currently enabled.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @returns True if Think Mode is enabled
   */
  async isThinkModeEnabled(frame: Frame): Promise<boolean> {
    const thinkToggle = await frame.$(grokThinkingSelectors.thinkModeToggle);
    if (!thinkToggle) {
      return false;
    }

    const ariaPressed = await thinkToggle.getAttribute('aria-pressed');
    return ariaPressed === 'true';
  }

  /**
   * Enable or disable Think Mode for extended reasoning.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param enabled - Whether to enable Think Mode
   */
  async setThinkMode(frame: Frame, enabled: boolean): Promise<void> {
    const thinkToggle = await frame.$(grokThinkingSelectors.thinkModeToggle);
    if (!thinkToggle) {
      throw ChatError.elementNotFound('Think mode toggle', grokThinkingSelectors.thinkModeToggle);
    }

    const isEnabled = await this.isThinkModeEnabled(frame);
    if (isEnabled !== enabled) {
      await thinkToggle.click();
      await frame.page()?.waitForTimeout(100);
    }
  }

  /**
   * Get thinking content from the last response.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @returns Thinking content or null if not available
   */
  async getThinkingContent(frame: Frame): Promise<string | null> {
    const thinkingContent = await frame.$(grokThinkingSelectors.thinkingContent);
    if (!thinkingContent) {
      return null;
    }

    // Expand if collapsed
    const expandButton = await frame.$(grokThinkingSelectors.thinkingExpandButton);
    if (expandButton) {
      const isExpanded = (await expandButton.getAttribute('aria-expanded')) === 'true';
      if (!isExpanded) {
        await expandButton.click();
        await frame.page()?.waitForTimeout(100);
      }
    }

    return await thinkingContent.textContent();
  }

  /**
   * Enable or disable extended thinking (alias for setThinkMode).
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param enabled - Whether to enable extended thinking
   * @param _budget - Unused, Grok doesn't have a configurable thinking budget
   */
  async setExtendedThinking(frame: Frame, enabled: boolean, _budget?: number): Promise<void> {
    await this.setThinkMode(frame, enabled);
  }

  // ============================================================================
  // DeepSearch (M-Grok-8)
  // ============================================================================

  /**
   * Check if DeepSearch is currently enabled.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @returns True if DeepSearch is enabled
   */
  async isDeepsearchEnabled(frame: Frame): Promise<boolean> {
    const deepsearchToggle = await frame.$(grokDeepsearchSelectors.deepsearchToggle);
    if (!deepsearchToggle) {
      return false;
    }

    const ariaPressed = await deepsearchToggle.getAttribute('aria-pressed');
    return ariaPressed === 'true';
  }

  /**
   * Enable or disable DeepSearch for comprehensive web search.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param enabled - Whether to enable DeepSearch
   */
  async setDeepsearch(frame: Frame, enabled: boolean): Promise<void> {
    const deepsearchToggle = await frame.$(grokDeepsearchSelectors.deepsearchToggle);
    if (!deepsearchToggle) {
      throw ChatError.elementNotFound(
        'DeepSearch toggle',
        grokDeepsearchSelectors.deepsearchToggle,
      );
    }

    const isEnabled = await this.isDeepsearchEnabled(frame);
    if (isEnabled !== enabled) {
      await deepsearchToggle.click();
      await frame.page()?.waitForTimeout(100);
    }
  }

  /**
   * Start a deep research session (alias for DeepSearch).
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param query - The research query
   * @param options - Optional research options
   * @yields ChatStreamEvent objects as research progresses
   */
  async *startDeepResearch(
    frame: Frame,
    query: string,
    options?: { maxDurationMs?: number },
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    // Enable DeepSearch where the toggle still exists; the 2026-12-02 UI has
    // none (its composer offers only the model menu Auto · Fast · Expert ·
    // Heavy · Build and an attach menu), so the deepest model is used instead
    // and the substitution is reported.
    const extraNotices: CapabilityNotice[] = [];
    if (await frame.$(grokDeepsearchSelectors.deepsearchToggle).catch(() => null)) {
      await this.setDeepsearch(frame, true);
      await frame.page()?.waitForTimeout(200);
    } else {
      const modelNotice = await this.selectGrokMode(frame, 'deep-think');
      const used = modelNotice?.used ?? 'Heavy';
      extraNotices.push({
        capability: 'deep-research',
        requested: 'DeepSearch',
        used,
        reason: 'not_offered',
        message: `Grok shows no DeepSearch toggle; used the "${used}" model instead`,
      });
      if (modelNotice) extraNotices.push(modelNotice);
    }

    const timeout = options?.maxDurationMs ?? 300000; // Default 5 minutes for research

    // Yield a research plan event
    const researchPlanEvent: ChatStreamEvent = {
      event: 'research_plan_created',
      steps: [
        { index: 0, description: 'Initial search', query },
        { index: 1, description: 'Analyzing sources' },
        { index: 2, description: 'Deep analysis with X data' },
        { index: 3, description: 'Synthesizing findings' },
      ],
      estimatedDurationMs: timeout,
    };
    yield researchPlanEvent;

    // Delegate to standard submitPrompt for streaming
    for await (const event of this.submitPrompt(frame, query, {
      timeout,
      deepResearch: true,
      extraNotices,
    })) {
      yield event;
    }
  }

  /** `ah ask` thinking level → Grok model row, most preferred first. */
  private static readonly MODE_MODELS: Record<string, string[]> = {
    instant: ['Fast'],
    think: ['Expert'],
    xthink: ['Expert', 'Heavy'],
    'deep-think': ['Heavy', 'Expert'],
  };

  /**
   * Select the Grok model for an `ah ask` thinking level through the
   * composer model menu ({@link grokModelMenuSelectors}). Never fails the
   * request: a level whose model is missing or disabled falls back to the
   * next one and is reported; no menu at all is reported and ignored.
   *
   * @returns a notice when the preferred model was not used, else null
   */
  async selectGrokMode(frame: Frame, level: string): Promise<CapabilityNotice | null> {
    const wanted = GrokAdapter.MODE_MODELS[level] ?? [level];
    const page = frame.page();
    try {
      const button = frame.locator(grokModelMenuSelectors.button).first();
      await button.waitFor({ state: 'visible', timeout: 15000 });
      await button.click();
      await frame
        .locator(grokModelMenuSelectors.row)
        .first()
        .waitFor({ state: 'visible', timeout: 5000 });
    } catch {
      await page.keyboard.press('Escape').catch(() => undefined);
      return {
        capability: level,
        requested: wanted[0],
        reason: 'not_offered',
        message: `Grok model menu not found; answered with the current model`,
      };
    }
    const rows = await frame.evaluate(
      (sel: string) =>
        (Array.from(document.querySelectorAll(sel)) as HTMLElement[])
          .filter(el => el.getClientRects().length > 0)
          .map(el => ({
            label: (el.innerText || '').split('\n')[0].trim(),
            checked: el.getAttribute('aria-checked') === 'true',
            disabled:
              el.getAttribute('aria-disabled') === 'true' || el.hasAttribute('data-disabled'),
          })),
      grokModelMenuSelectors.row,
    );
    const choice = wanted.find(w => rows.some(r => r.label === w && !r.disabled));
    if (choice) {
      const row = rows.find(r => r.label === choice);
      if (!row?.checked) {
        await frame
          .locator(grokModelMenuSelectors.row, { hasText: new RegExp(`^\\s*${choice}\\b`) })
          .first()
          .click()
          .catch(() => undefined);
      }
    }
    await page.keyboard.press('Escape').catch(() => undefined);
    if (choice === wanted[0]) return null;
    const missing = rows.find(r => r.label === wanted[0]);
    return {
      capability: level,
      requested: wanted[0],
      ...(choice ? { used: choice } : {}),
      reason: missing?.disabled ? 'quota_exhausted' : 'not_offered',
      message:
        `Grok "${wanted[0]}" is ${missing?.disabled ? 'disabled right now' : 'not offered'} ` +
        `(models: ${rows.map(r => r.label).join(', ')})` +
        (choice ? `; used "${choice}"` : '; answered with the current model'),
    };
  }

  // ============================================================================
  // Grok Imagine (M-Grok-9)
  // ============================================================================

  /**
   * Navigate to the Imagine interface for image/video generation.
   *
   * @param frame - The Playwright Frame
   */
  async openImagine(frame: Frame): Promise<void> {
    const currentUrl = frame.url();
    let imagineUrl: string;

    if (currentUrl && currentUrl !== 'about:blank') {
      try {
        const baseUrl = new URL(currentUrl);
        imagineUrl = new URL('/imagine', baseUrl.origin).toString();
      } catch {
        imagineUrl = '/imagine';
      }
    } else {
      imagineUrl = 'https://grok.com/imagine';
    }

    await frame.goto(imagineUrl, { waitUntil: 'domcontentloaded' });
  }

  /**
   * Generate image with Grok Imagine (Premium feature).
   *
   * @param frame - The Playwright Frame containing the Grok Imagine UI
   * @param prompt - The image generation prompt
   * @param options - Optional image generation options
   * @returns Array of generated images
   */
  async generateImage(
    frame: Frame,
    prompt: string,
    options?: GrokImageOptions,
  ): Promise<GeneratedImage[]> {
    // Ensure we're on the Imagine page
    const currentUrl = frame.url();
    if (!currentUrl.includes('/imagine')) {
      await this.openImagine(frame);
    }

    // Find and fill the prompt input
    const promptInput = await frame.$(grokImagineSelectors.imagineInput);
    if (!promptInput) {
      throw ChatError.elementNotFound('Imagine prompt input', grokImagineSelectors.imagineInput);
    }

    await promptInput.fill(prompt);

    // Set style if specified
    if (options?.style) {
      const styleSelector = await frame.$(grokImagineSelectors.styleSelector);
      if (styleSelector) {
        await styleSelector.click();
        // Select the style option
        const styleOption = await frame.$(`[data-style="${options.style}"]`);
        if (styleOption) {
          await styleOption.click();
        }
      }
    }

    // Set aspect ratio if specified
    if (options?.aspectRatio) {
      const aspectRatioSelector = await frame.$(grokImagineSelectors.aspectRatioSelector);
      if (aspectRatioSelector) {
        await aspectRatioSelector.click();
        // Select the aspect ratio option
        const ratioOption = await frame.$(`[data-aspect-ratio="${options.aspectRatio}"]`);
        if (ratioOption) {
          await ratioOption.click();
        }
      }
    }

    // Click generate button
    const generateButton = await frame.$(grokImagineSelectors.generateButton);
    if (!generateButton) {
      throw ChatError.elementNotFound('Generate image button', grokImagineSelectors.generateButton);
    }

    await generateButton.click();

    // Wait for images to generate (up to 60 seconds)
    try {
      await frame.waitForSelector(grokImagineSelectors.imageResult, {
        state: 'visible',
        timeout: 60000,
      });
    } catch {
      throw ChatError.timeout('image generation', 60000);
    }

    // Collect generated images
    const imageElements = await frame.$$(grokImagineSelectors.imageResult);
    const images: GeneratedImage[] = [];

    for (const imageEl of imageElements) {
      const imgTag = await imageEl.$('img');
      if (imgTag) {
        const url = await imgTag.getAttribute('src');
        if (url) {
          images.push({
            url,
            prompt,
          });
        }
      }
    }

    return images;
  }

  // ============================================================================
  // Real-Time X Data (M-Grok-10)
  // ============================================================================

  /**
   * Check if real-time X data integration is enabled.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @returns True if real-time X data is enabled
   */
  async isRealtimeDataEnabled(frame: Frame): Promise<boolean> {
    const realtimeToggle = await frame.$(grokFeatureSelectors.realtimeDataToggle);
    if (!realtimeToggle) {
      // Real-time X data is usually on by default if toggle is not found
      return true;
    }

    const ariaPressed = await realtimeToggle.getAttribute('aria-pressed');
    return ariaPressed === 'true';
  }

  /**
   * Enable or disable real-time X/Twitter data in responses.
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param enabled - Whether to enable real-time X data
   */
  async setRealtimeData(frame: Frame, enabled: boolean): Promise<void> {
    const realtimeToggle = await frame.$(grokFeatureSelectors.realtimeDataToggle);
    if (!realtimeToggle) {
      // Toggle not found - real-time data may be always on
      if (!enabled) {
        console.warn('Real-time X data toggle not found. Cannot disable.');
      }
      return;
    }

    const isEnabled = await this.isRealtimeDataEnabled(frame);
    if (isEnabled !== enabled) {
      await realtimeToggle.click();
      await frame.page()?.waitForTimeout(100);
    }
  }

  // ============================================================================
  // Web Search (using DeepSearch as implementation)
  // ============================================================================

  /**
   * Enable or disable web search (uses DeepSearch).
   *
   * @param frame - The Playwright Frame containing the Grok UI
   * @param enabled - Whether to enable web search
   */
  async setWebSearch(frame: Frame, enabled: boolean): Promise<void> {
    // Grok's web search is integrated via DeepSearch
    await this.setDeepsearch(frame, enabled);
  }
}

// Re-export selectors for direct access
export {
  grokSelectors,
  grokAuthSelectors,
  grokHistorySelectors,
  grokModelSelectors,
  grokThinkingSelectors,
  grokDeepsearchSelectors,
  grokImagineSelectors,
  grokFeatureSelectors,
} from './selectors.js';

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
 * @see ../docs/ChatGPT.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
 */

import type { ElementHandle, Frame } from 'playwright';
import { ChatServiceAdapter, MessageRole, ChatSession } from '../base-adapter.js';
import type { Selector } from '../selector.js';
import {
  ChatFeature,
  type ModelInfo,
  type CapabilityNotice,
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
import { describeComposerState } from '../composer-state.js';
import { adapterTrace } from '../trace.js';
import { cleanDeepResearchReport } from './deep-research.js';
import { readChatGptPowerSlider, chatGptLevelFallbackNotice } from './intelligence.js';
import { voiceModeControlsFor } from '../../voice/providers.js';
import {
  PageVoiceSession,
  type VoiceModeControls,
  type WebVoiceSessionAdapter,
  type WebVoiceSessionOptions,
} from '../../voice/web-voice-session.js';
import { chooseChatGptAnswer, markChatGptPriorAnswers, readChatGptAnswer } from './answer-dom.js';

/**
 * ChatGPT adapter for browser automation.
 * Extends ChatServiceAdapter to provide ChatGPT-specific functionality.
 *
 * This adapter automates the ChatGPT web interface at https://chatgpt.com
 * for prompt submission, response streaming, and conversation management.
 */
export class ChatGptAdapter extends ChatServiceAdapter implements WebVoiceSessionAdapter {
  /** Unique service identifier */
  readonly serviceId = 'chatgpt';

  /** Human-readable service name */
  readonly displayName = 'ChatGPT';

  /** Primary URL for the ChatGPT web interface */
  readonly primaryUrl = 'https://chatgpt.com';

  /** ChatGPT conversations live at `/c/{id}`. */
  protected conversationUrlSegment(): string {
    return 'c';
  }

  /**
   * Features supported by the ChatGPT adapter.
   * Includes DeepResearch which requires Plus/Pro but is fully implemented.
   * Additional features (ExtendedThinking, AgentMode, etc.)
   * are available on Plus/Pro tiers but not yet implemented.
   */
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
    // Check for logged-OUT indicators FIRST — a "Log in" / "Sign up" wall is a strong
    // negative signal, and the anonymous chatgpt.com page also renders profile-ish
    // controls (e.g. `[data-testid="accounts-profile-button"]`) that would otherwise
    // false-positive the logged-in heuristics below.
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
    const selectors = [
      '[data-testid="profile-button"]',
      'button[aria-label="Open profile menu"]',
      'button[aria-label*="profile"]',
      'nav[aria-label="Chat history"]',
    ];
    const ignoredLabels = new Set([
      'chat history',
      'new chat',
      'search chats',
      'images',
      'apps',
      'deep research',
      'codex',
      'projects',
      'settings',
      'upgrade plan',
      'free',
    ]);

    try {
      for (const selector of selectors) {
        const element = await frame.$(selector);
        if (!element) {
          continue;
        }

        const text = await element.textContent();
        if (text) {
          const lines = text
            .split('\n')
            .map(line => line.trim())
            .filter(Boolean);
          for (const line of lines) {
            const normalized = line.toLowerCase();
            if (ignoredLabels.has(normalized)) {
              continue;
            }
            if (/^[a-z][a-z0-9 ._-]{1,}$/i.test(line) && !line.includes('@')) {
              return line;
            }
          }
        }

        const label = await element.getAttribute('aria-label');
        if (label && label.includes("'s")) {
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
   * Prompts longer than this are pasted (and become a file attachment) rather
   * than typed into the message textarea. ChatGPT's composer rejects/clips very
   * long text, and a huge inline message would also blow the model context;
   * attaching lets ChatGPT ingest the document. ~12k chars is well under the
   * textarea's practical limit while still catching real "review this file"
   * payloads (e.g. a repomix bundle).
   */
  private static readonly LARGE_PROMPT_PASTE_THRESHOLD = 12000;

  /**
   * Upper bound for the composer to appear and become editable. Opening an
   * existing conversation (`ah ask --session`) renders the whole thread first;
   * a thread holding a long Pro answer and a multi-megabyte attachment was
   * measured at ~10s to DOMContentLoaded alone, and on a loaded host (e.g. right
   * after the previous `ah ask` released the browser) the composer showed up
   * later than the selector's default 10s wait, failing with "Element not
   * found: Main prompt input textarea". Waiting is cheap when the composer is
   * already there.
   */
  private static readonly COMPOSER_READY_TIMEOUT_MS = 90000;

  /**
   * Upper bound for entering the message text. The text is inserted in one
   * operation, so this only has to cover the page being busy (e.g. still
   * ingesting a multi-megabyte pasted attachment), not per-key round-trips.
   */
  private static readonly COMPOSER_INPUT_TIMEOUT_MS = 120000;

  /**
   * Attribute set on the assistant turns that exist before a prompt is sent,
   * so the answer read afterwards is the new one, never the previous answer of
   * a continued conversation.
   */
  private static readonly PRIOR_ANSWER_MARKER = 'data-ah-prior-answer';

  /**
   * Wait until the composer exists, is visible and accepts input, and return it.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param timeoutMs - How long to wait before failing
   * @throws ChatError ElementNotFound when the composer never becomes editable
   */
  private async waitForComposerReady(
    frame: Frame,
    timeoutMs: number = ChatGptAdapter.COMPOSER_READY_TIMEOUT_MS,
  ): Promise<ElementHandle> {
    const builder = this.inputSelector() as import('../selector.js').SelectorBuilder;
    const deadline = Date.now() + timeoutMs;
    let lastState = 'not present';
    while (Date.now() < deadline) {
      const input = await builder.findOn(frame).catch(() => null);
      if (input) {
        const state = await input
          .evaluate(el => {
            const node = el as HTMLElement;
            const editable =
              node.getAttribute('contenteditable') === 'true' ||
              node.tagName === 'TEXTAREA' ||
              node.tagName === 'INPUT';
            const disabled =
              (node as HTMLTextAreaElement).disabled === true ||
              node.getAttribute('aria-disabled') === 'true';
            const visible = node.getClientRects().length > 0;
            if (!visible) return 'hidden';
            if (!editable) return 'not editable';
            if (disabled) return 'disabled';
            return 'ready';
          })
          .catch(() => 'detached');
        if (state === 'ready') return input;
        lastState = state;
      }
      await new Promise(resolve => setTimeout(resolve, 250));
    }
    throw ChatError.elementNotFound(builder.all().join(', '), 'Main prompt input textarea', {
      waitedMs: timeoutMs,
      lastState,
    });
  }

  /**
   * Put `text` into the composer in a single operation and confirm it landed.
   *
   * Playwright's `fill` inserts the whole string as one input event (and also
   * works on the contenteditable composer), after waiting for the element to
   * be visible, enabled and editable. Typing key by key is the fallback only:
   * with a large attachment being processed the page answers each keystroke
   * slowly, and a 290-character question timed out after 60s that way, and a
   * typed newline is an Enter key press, which sends the message early.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param text - The message to enter
   */
  private async enterComposerText(frame: Frame, text: string): Promise<void> {
    const input = await this.waitForComposerReady(frame);
    const normalize = (s: string) => s.replace(/\s+/g, ' ').trim();
    const expected = normalize(text).slice(0, 64);
    const landed = async () => {
      const current = await input
        .evaluate(el => (el as HTMLElement).innerText ?? el.textContent ?? '')
        .catch(() => '');
      return normalize(current).includes(expected);
    };
    // `fill` replaces the composer's whole content. When the composer holds an
    // app mention (Deep research is one since 2026-12), that would delete it,
    // and the prompt would go out as a plain chat message (observed
    // 2026-12-03). Append behind the mention instead, as one input event.
    const hasMention = await input
      .evaluate(el => (el as Element).querySelector('[app-mention-name]') !== null)
      .catch(() => false);
    if (hasMention) {
      await input
        .evaluate(el => {
          const editor = el as HTMLElement;
          editor.focus();
          const range = document.createRange();
          range.selectNodeContents(editor);
          range.collapse(false);
          const selection = window.getSelection();
          selection?.removeAllRanges();
          selection?.addRange(range);
        })
        .catch(() => undefined);
      await frame.page().keyboard.insertText(text);
      if (await landed()) return;
    }
    try {
      await input.fill(text, { timeout: ChatGptAdapter.COMPOSER_INPUT_TIMEOUT_MS });
      if (await landed()) return;
    } catch (error) {
      console.warn('[ChatGptAdapter] composer fill failed, falling back to typing:', error);
    }
    await this.typeIntoInput(frame, text);
  }

  /**
   * How long to keep trying to send before reporting that the message is
   * stuck in the composer. ChatGPT keeps the send button disabled while a
   * pasted attachment is still being processed, which can take minutes for a
   * multi-megabyte buffer; without this check a click on the disabled button
   * went unnoticed and the poll then waited out the whole `--timeout`.
   */
  private static readonly SEND_CONFIRM_TIMEOUT_MS = 180000;

  /** Interval between send attempts while the message is still unsent. */
  private static readonly SEND_RETRY_INTERVAL_MS = 10000;

  /**
   * Click send (Enter as fallback) and wait until the message has left the
   * composer or a response has started, retrying the send meanwhile.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param text - The message that was entered
   * @throws ChatError StreamingError when the message is still unsent at the deadline
   */
  private async sendAndConfirm(frame: Frame, text: string): Promise<void> {
    const builder = this.inputSelector() as import('../selector.js').SelectorBuilder;
    const normalize = (s: string) => s.replace(/\s+/g, ' ').trim();
    const expected = normalize(text).slice(0, 64);
    const send = async () => {
      try {
        await this.clickSubmit(frame);
      } catch {
        await frame
          .page()
          .keyboard.press('Enter')
          .catch(() => undefined);
      }
    };
    const stillInComposer = async () => {
      const input = await builder.findOn(frame).catch(() => null);
      if (!input) return false;
      const current = await input
        .evaluate(el => (el as HTMLElement).innerText ?? el.textContent ?? '')
        .catch(() => '');
      return expected.length > 0 && normalize(current).includes(expected);
    };

    await send();
    const deadline = Date.now() + ChatGptAdapter.SEND_CONFIRM_TIMEOUT_MS;
    let nextAttempt = Date.now() + ChatGptAdapter.SEND_RETRY_INTERVAL_MS;
    while (Date.now() < deadline) {
      if (!(await stillInComposer()) || (await this.isStreaming(frame))) return;
      if (Date.now() >= nextAttempt) {
        nextAttempt = Date.now() + ChatGptAdapter.SEND_RETRY_INTERVAL_MS;
        await send();
      }
      await new Promise(resolve => setTimeout(resolve, 500));
    }
    throw ChatError.streamingError(
      `The message was not sent: it is still in the ChatGPT composer after ${Math.round(
        ChatGptAdapter.SEND_CONFIRM_TIMEOUT_MS / 1000,
      )}s of send attempts (the send button stays disabled while an attachment is processed).`,
      true,
    );
  }

  /**
   * The part of a new answer snapshot to print as a `text_delta`.
   *
   * Snapshots are Markdown converted from the DOM, and the conversion closes a
   * code block that is still streaming, so a later snapshot is not a prefix of
   * an earlier one and naive deltas reprinted the whole answer each time a
   * code block grew. A trailing closing fence is therefore held back until
   * more follows it. When a snapshot does not continue what was printed (the
   * page re-rendered), nothing is printed for it; the final answer is
   * authoritative either way.
   *
   * @param streamed - What has been printed so far
   * @param content - The new snapshot
   * @returns the text to print and the new printed total
   */
  static streamDelta(streamed: string, content: string): { text: string; streamed: string } {
    const printable = content.replace(/\n`{3,}\s*$/, '');
    if (printable.startsWith(streamed)) {
      return { text: printable.slice(streamed.length), streamed: printable };
    }
    return { text: '', streamed: printable };
  }

  /**
   * Read the final answer once the turn has settled: ChatGPT's own Copy output
   * when it is plausible, otherwise the DOM-to-Markdown conversion.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns the answer as Markdown, or '' when no answer is on the page
   */
  private async readFinalAnswer(frame: Frame): Promise<string> {
    const read = await frame
      .evaluate(readChatGptAnswer, {
        copy: true,
        priorMarker: ChatGptAdapter.PRIOR_ANSWER_MARKER,
      })
      .catch(error => {
        console.warn('[ChatGptAdapter] reading the final answer failed:', error);
        return null;
      });
    if (!read) return '';
    if (read.copyError) {
      console.warn(`[ChatGptAdapter] using the DOM conversion: ${read.copyError}`);
    }
    return chooseChatGptAnswer(read);
  }

  /**
   * Paste a large buffer into the composer so ChatGPT converts it to a file
   * attachment. A synthetic `paste` event carrying a `DataTransfer` is dispatched
   * (no dependency on the OS clipboard, which may be unavailable on a headless
   * host), then we wait for the attachment chip to appear.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param text - The content to attach
   */
  private async pasteAsAttachment(frame: Frame, text: string): Promise<void> {
    const input = await this.waitForComposerReady(frame);
    await input.focus();
    await input.evaluate((el, payload) => {
      const dt = new DataTransfer();
      dt.setData('text/plain', payload);
      el.dispatchEvent(
        new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }),
      );
    }, text);

    // Wait for ChatGPT to ingest the paste into an attachment chip (it shows a
    // file/“Pasted text” card and an upload spinner). Poll for it, then for the
    // spinner to clear, up to a bound.
    const page = frame.page();
    const attachDeadline = Date.now() + 30000;
    const attachmentSelector =
      '[data-testid*="attachment"], [class*="attachment"], button[aria-label*="Remove"], [data-testid="composer-attachment"]';
    while (Date.now() < attachDeadline) {
      const hasAttachment = await frame
        .evaluate(sel => !!document.querySelector(sel), attachmentSelector)
        .catch(() => false);
      if (hasAttachment) break;
      await page.waitForTimeout(500);
    }

    // The attachment uploads/processes asynchronously; while it does, ChatGPT
    // keeps the composer disabled (contenteditable false / aria-disabled) and
    // shows an upload spinner. If we start typing the follow-up instruction
    // during this window, `typeIntoInput` fires keystrokes into a non-editable
    // element and times out. Wait for the composer to become actionable AND the
    // upload spinner to clear before returning, with a generous deadline (large
    // buffers on a loaded host can take a while to process).
    const readyDeadline = Date.now() + 90000;
    const spinnerSelector =
      '[class*="spinner"], [class*="uploading"], [aria-busy="true"], svg[class*="animate-spin"], [data-testid*="uploading"]';
    while (Date.now() < readyDeadline) {
      const ready = await frame
        .evaluate(
          ({ inputSel, spinnerSel }) => {
            const input = document.querySelector(inputSel) as HTMLElement | null;
            if (!input) return false;
            // Composer must be editable and not explicitly disabled.
            const editable =
              input.getAttribute('contenteditable') === 'true' || input.tagName === 'TEXTAREA';
            const disabled =
              (input as HTMLTextAreaElement).disabled === true ||
              input.getAttribute('aria-disabled') === 'true';
            if (!editable || disabled) return false;
            // No upload/processing spinner still visible.
            const spinnerActive = !!document.querySelector(spinnerSel);
            return !spinnerActive;
          },
          {
            inputSel:
              '#prompt-textarea, div[contenteditable="true"], textarea[data-testid], form textarea',
            spinnerSel: spinnerSelector,
          },
        )
        .catch(() => false);
      if (ready) break;
      await page.waitForTimeout(500);
    }
    // Give any remaining processing a final moment to settle.
    await page.waitForTimeout(1000);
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
   * 6. Yields 'completed' when stop button disappears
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

    // The page may still be rendering (a continued conversation renders its
    // whole history first). Wait, bounded, for a usable composer before any
    // interaction instead of failing on the first look.
    await this.waitForComposerReady(frame);

    // ChatGPT remembers the last-used intelligence/reasoning mode across sessions,
    // so the requested mode must be selected explicitly on every submit. Without
    // this the query silently runs in whatever mode was last active.
    const notices: CapabilityNotice[] = [];
    if (options?.mode) {
      const notice = await this.selectIntelligenceMode(frame, options.mode);
      if (notice) notices.push(notice);
    }

    // Step 1: Put the prompt into the composer. A very large prompt won't fit in
    // the message textarea (and would blow the context if it did), so paste it —
    // ChatGPT converts a large pasted buffer into a file attachment. A short
    // instruction is then typed as the actual message referencing it.
    let sentText = prompt;
    if (prompt.length > ChatGptAdapter.LARGE_PROMPT_PASTE_THRESHOLD) {
      // `ah ask -f <file> "<question>"` (and `--attach-bundle`) joins sections
      // with "\n\n---\n\n", placing the question at the end. Also support
      // "<instruction>\n\n<huge content>" where a short instruction is at the start.
      const tailSep = prompt.lastIndexOf('\n\n---\n\n');
      const tail = tailSep > 0 ? prompt.slice(tailSep + 7).trim() : '';
      const head = tailSep > 0 ? prompt.slice(0, tailSep) : '';
      const useTail =
        tail.length > 0 &&
        tail.length <= 2000 &&
        head.length > ChatGptAdapter.LARGE_PROMPT_PASTE_THRESHOLD;

      const sep = prompt.indexOf('\n\n');
      const lead = sep > 0 ? prompt.slice(0, sep).trim() : '';
      const body = sep > 0 ? prompt.slice(sep + 2) : prompt;
      const useLead =
        !useTail &&
        lead.length > 0 &&
        lead.length <= 500 &&
        body.length > ChatGptAdapter.LARGE_PROMPT_PASTE_THRESHOLD;

      const attachmentText = useTail ? head : useLead ? body : prompt;
      const messageText = useTail
        ? tail
        : useLead
          ? lead
          : 'Please review the attached content thoroughly and report your findings in detail.';
      await this.pasteAsAttachment(frame, attachmentText);
      await this.enterComposerText(frame, messageText);
      sentText = messageText;
    } else {
      await this.enterComposerText(frame, prompt);
    }

    // Remember which answers were already on the page (a continued
    // conversation), so only the answer to this prompt is ever read.
    await frame
      .evaluate(markChatGptPriorAnswers, ChatGptAdapter.PRIOR_ANSWER_MARKER)
      .catch(() => 0);

    if (options?.deepResearch) {
      const composer = await frame
        .evaluate(sel => {
          const editor = document.querySelector('[contenteditable="true"][role="textbox"]');
          return `chars=${(editor as HTMLElement | null)?.innerText.length ?? -1} mention=${document.querySelector(sel) !== null}`;
        }, ChatGptAdapter.DEEP_RESEARCH_MENTION)
        .catch(() => 'unreadable');
      adapterTrace('chatgpt', `deep research composer before send: ${composer}`);
    }

    // Step 2: Click the send button, fall back to pressing Enter, and make sure
    // the message actually left the composer.
    await this.sendAndConfirm(frame, sentText);

    // Step 3: Yield 'started' event
    yield { event: 'started', timestamp: new Date() } as ChatStreamEvent;

    // Step 4: Poll the DOM directly for response content.
    // This is more resilient to UI changes than MutationObserver.
    let lastContent = '';
    // What the `text_delta` events have printed so far (see `streamDelta`).
    let streamed = '';
    let lastChangeTime = Date.now();
    let responseAppeared = false;
    // Tracks the most recent moment we observed an in-progress ("streaming")
    // signal. A reasoning ("Thinking") model spends long silent gaps between
    // steps where the extracted text doesn't change; we must NOT conclude the
    // turn just because the text was momentarily stable. We only break once the
    // streaming signal has been *continuously* absent for the stability window,
    // so a brief flicker of the stop button mid-reasoning can't end the poll
    // early on the reasoning preamble.
    let lastStreamingTime = Date.now();
    // For deep research, use a much longer stability threshold since the
    // response text may not change for minutes during the research phase. For
    // regular queries use a generous window so reasoning models — whose answer
    // renders only after a silent thinking phase — are not cut off prematurely.
    const isExtendedReasoning =
      options?.deepResearch ||
      options?.mode === 'deep-think' ||
      options?.mode === 'xthink' ||
      options?.mode === 'think';
    const stabilityThresholdMs = options?.deepResearch
      ? 60000
      : options?.mode === 'deep-think'
        ? 15000
        : 6000;
    // For regular instant queries, give up after 30s if no response appears.
    // For deep research and extended reasoning (e.g. Pro Extended), wait the
    // full timeout since reasoning can take many minutes before text renders.
    const maxWaitForResponseMs = isExtendedReasoning ? timeout : Math.min(timeout, 30000);
    const page0 = frame.page();
    let deepResearchFrameSeen = false;
    let lastDeepResearchTrace = 0;

    while (Date.now() - startTime < timeout) {
      const content = await this.extractLastResponseContent(frame, {
        deepResearch: options?.deepResearch,
      });
      const streaming = await this.isStreaming(frame);
      if (streaming) {
        lastStreamingTime = Date.now();
      }
      // The turn is "settled" only when content has been stable AND no streaming
      // signal has been seen, both for the full stability window. Requiring the
      // streaming signal to be continuously absent (not just absent right now)
      // rides through the silent gaps of a reasoning model.
      const settled =
        Date.now() - lastChangeTime > stabilityThresholdMs &&
        Date.now() - lastStreamingTime > stabilityThresholdMs;

      if (content && content !== prompt && !prompt.startsWith(content)) {
        if (content !== lastContent) {
          if (!responseAppeared) {
            responseAppeared = true;
          }

          const delta = ChatGptAdapter.streamDelta(streamed, content);
          streamed = delta.streamed;
          if (delta.text.trim()) {
            yield { event: 'text_delta', content: delta.text } as ChatStreamEvent;
          }

          lastContent = content;
          lastChangeTime = Date.now();
        } else if (responseAppeared && settled) {
          break;
        }
      } else if (!responseAppeared && Date.now() - startTime > maxWaitForResponseMs) {
        // No assistant text has been extracted yet and the no-response window
        // elapsed. Before giving up, check whether a response is actively
        // generating — the assistant turn can sit in a `aria-busy`/
        // `result-streaming` state (no extractable text yet) for longer than
        // `maxWaitForResponseMs`, especially on slow/headless hosts. If it is
        // still streaming, keep waiting (up to the overall `timeout`).
        if (streaming) {
          await new Promise(resolve => setTimeout(resolve, 1000));
          continue;
        }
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

      if (responseAppeared && settled) {
        break;
      }

      if (options?.deepResearch && Date.now() - lastDeepResearchTrace > 30000) {
        lastDeepResearchTrace = Date.now();
        const frames = page0
          .frames()
          .map(f => new URL(f.url() || 'about:blank').host || f.url())
          .join(',');
        const heads: string[] = [];
        for (const f of page0.frames()) {
          if (f === page0.mainFrame()) continue;
          const head = await f
            .evaluate(() => (document.body?.innerText ?? '').replace(/\s+/g, ' ').trim())
            .catch(() => '');
          heads.push(`${head.length}:${JSON.stringify(head.slice(0, 80))}`);
        }
        adapterTrace(
          'chatgpt',
          `deep research wait: reportChars=${content.length} frames=[${frames}] texts=[${heads.join(' ')}] url=${new URL(frame.url()).pathname}`,
        );
      }
      if (
        options?.deepResearch &&
        !responseAppeared &&
        !deepResearchFrameSeen &&
        Date.now() - startTime > 180000
      ) {
        deepResearchFrameSeen = page0
          .frames()
          .some(f => /web-sandbox\.oaiusercontent\.com/.test(f.url()));
        if (!deepResearchFrameSeen) {
          throw ChatError.streamingError(
            'ChatGPT started no Deep research run within 180s (no Deep research app frame). ' +
              `Page state: ${await describeComposerState(frame)}`,
            true,
          );
        }
      }

      // Poll less frequently for deep research (every 5s instead of 50ms)
      // since research runs for 10-30 minutes.
      const pollMs = options?.deepResearch ? 5000 : ChatGptAdapter.STREAMING_POLL_INTERVAL_MS;
      await new Promise(resolve => setTimeout(resolve, pollMs));
    }

    // Emit the final answer as the authoritative response. Polling yields
    // `text_delta` events for live display, but a slow response can re-render so
    // that a later snapshot is not a prefix of the earlier one; accumulating the
    // deltas would then duplicate text. The consumer prefers this `content`.
    // Once the turn has settled, read it one last time as Markdown, preferring
    // ChatGPT's own Copy serialization (see `answer-dom.ts`).
    let finalContent = lastContent;
    if (responseAppeared && !options?.deepResearch) {
      const answer = await this.readFinalAnswer(frame);
      if (answer && answer !== prompt) {
        finalContent = answer;
      }
    }
    // Print the rest of the answer (e.g. a code block's closing fence that
    // `streamDelta` held back) when it continues what was streamed.
    if (finalContent.startsWith(streamed) && finalContent.length > streamed.length) {
      yield {
        event: 'text_delta',
        content: finalContent.slice(streamed.length),
      } as ChatStreamEvent;
    }
    const durationMs = Date.now() - startTime;
    yield {
      event: 'completed',
      durationMs,
      content: finalContent,
      ...(notices.length > 0 ? { notices } : {}),
    } as ChatStreamEvent;
  }

  /**
   * Extract the last assistant response from the DOM, as Markdown.
   */
  private async extractLastResponseContent(
    frame: Frame,
    options?: { deepResearch?: boolean },
  ): Promise<string> {
    // For deep research, the report is rendered inside a nested iframe
    // (about:blank frame named "root" inside the deep research sandbox).
    if (options?.deepResearch) {
      // The report is in the cross-origin "Deep research" app iframe (and its
      // nested frames), whose header reads "Research completed in <1m ·
      // 9 citations · 72 searches" once the run is done (observed
      // 2026-12-03). Before that the frame shows progress, and the transcript
      // only the acknowledgement ("Deep Research has started working on your
      // request …"): neither is the answer, so nothing is returned until the
      // completion line is there.
      return ChatGptAdapter.readCompletedDeepResearchReport(frame);
    }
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
          if (text.length > 500) return text;
        } catch {
          /* cross-origin or detached frame */
        }
      }
    }

    // The newest answer (never one that predates the current prompt), converted
    // to Markdown. See `answer-dom.ts` for the page structure this reads and
    // why citation chips are not answer blocks.
    const read = await frame
      .evaluate(readChatGptAnswer, { priorMarker: ChatGptAdapter.PRIOR_ANSWER_MARKER })
      .catch(() => null);
    return read?.markdown ?? '';
  }

  /**
   * The finished Deep research report, or '' while the run is in progress.
   * Reads every frame of the page (the report lives in a cross-origin app
   * iframe, which Playwright can evaluate in); see {@link cleanDeepResearchReport}.
   */
  private static async readCompletedDeepResearchReport(frame: Frame): Promise<string> {
    const page = frame.page();
    const texts: string[] = [];
    for (const f of page.frames()) {
      if (f === page.mainFrame()) continue;
      const text = await f.evaluate(() => document.body?.innerText?.trim() ?? '').catch(() => '');
      if (text) texts.push(text);
    }
    return cleanDeepResearchReport(texts);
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
    // ChatGPT signals an in-progress turn several ways; check all of them. The
    // most reliable across UI changes is the **stop button** in the composer,
    // which is present for the *entire* generation including the silent gaps a
    // reasoning ("Thinking") model spends between steps. `aria-busy` /
    // `.result-streaming` / `.result-thinking` cover token streaming and the
    // visible thinking indicator.
    const busy = await frame
      .evaluate(() => {
        const indicators = Array.from(
          document.querySelectorAll<HTMLElement>(
            '[data-message-author-role="assistant"] [aria-busy="true"], ' +
              '.result-streaming, .result-thinking, ' +
              'button[data-testid="stop-button"], button[aria-label*="Stop"]',
          ),
        );
        return indicators.some(
          element =>
            element.offsetWidth > 0 ||
            element.offsetHeight > 0 ||
            element.getClientRects().length > 0,
        );
      })
      .catch(() => false);
    if (busy) {
      return true;
    }

    // Fallback: the adapter's configured stop selector.
    const stopSelectorObj = this.stopSelector();
    if (!stopSelectorObj) {
      return false;
    }
    const builder = stopSelectorObj as import('../selector.js').SelectorBuilder;
    const stopButton = await builder.findOn(frame);
    if (!stopButton) {
      return false;
    }
    return stopButton.isVisible();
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

    if (messages.length > 0) {
      return messages;
    }

    // Fallback for current ChatGPT UI where turns use data-user-message-bubble /
    // data-markdown-text-style="assistant-message" instead of data-message-author-role
    const fallbackElements = await frame
      .$$('[data-user-message-bubble="true"], [data-markdown-text-style="assistant-message"]')
      .catch(() => []);
    for (const element of fallbackElements) {
      const isUser = (await element.getAttribute('data-user-message-bubble')) === 'true';
      const content = (await element.textContent())?.trim() ?? '';
      if (!content) {
        continue;
      }
      messages.push({
        role: isUser ? MessageRole.User : MessageRole.Assistant,
        content,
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
    // Scrape the sidebar's `/c/{id}` anchors via the shared base helper (which
    // extracts ids through `conversationIdFromUrl` and applies dedup + limit).
    return this.listChatsFromSidebar(frame, options);
  }

  /**
   * Enumerate existing ChatGPT conversation threads from the history sidebar.
   *
   * Backs `ah threads list --service chatgpt`. ChatGPT renders each thread as an
   * `<a href="/c/{id}">` in the "Chat history" nav, but the list is lazily
   * rendered/virtualized, so we scroll the nav to load more entries before
   * scraping. Falls back to a diagnostic error (listing sidebar candidates) when
   * nothing is found, rather than silently returning `[]`.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param options - Optional listing options (`limit`)
   */
  async listThreads(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    const targetLimit = options?.limit && options.limit > 0 ? options.limit : 2000;

    // 1. Try in-page authenticated `/backend-api/conversations` pagination across
    //    all workspaces (personal + Team/Enterprise accounts) first.
    const apiResult = await frame
      .evaluate(async (maxItems: number) => {
        const out: { id: string; title?: string; url?: string }[] = [];
        const seen = new Set<string>();
        let apiOk = false;
        try {
          const sessResp = await fetch('/api/auth/session', { credentials: 'include' });
          if (sessResp.ok) {
            const sess = (await sessResp.json()) as { accessToken?: string };
            const token = sess?.accessToken;
            if (token) {
              const workspaceIds: (string | undefined)[] = [undefined];
              try {
                const cookieMatch = document.cookie.match(/(?:^|;\s*)_account=([^;]+)/);
                if (cookieMatch?.[1]) {
                  const cookieAcc = decodeURIComponent(cookieMatch[1]).trim();
                  if (cookieAcc && !workspaceIds.includes(cookieAcc)) {
                    workspaceIds.push(cookieAcc);
                  }
                }
                const accResp = await fetch('/backend-api/accounts/check/v4-2023-04-27', {
                  headers: { Authorization: `Bearer ${token}`, Accept: 'application/json' },
                  credentials: 'include',
                });
                if (accResp.ok) {
                  const accData = (await accResp.json()) as {
                    accounts?: Record<string, { account?: { account_id?: string } }>;
                  };
                  if (accData?.accounts) {
                    for (const key of Object.keys(accData.accounts)) {
                      const id = accData.accounts[key]?.account?.account_id || key;
                      if (id && id !== 'default' && !workspaceIds.includes(id)) {
                        workspaceIds.push(id);
                      }
                    }
                  }
                }
              } catch {
                /* best effort workspace discovery */
              }

              for (const wsId of workspaceIds) {
                const headers: Record<string, string> = {
                  Authorization: `Bearer ${token}`,
                  Accept: 'application/json',
                };
                if (wsId) {
                  headers['ChatGPT-Account-Id'] = wsId;
                }
                let offset = 0;
                const pageSize = 100;
                while (out.length < maxItems && offset < 5000) {
                  const resp = await fetch(
                    `/backend-api/conversations?offset=${offset}&limit=${pageSize}&order=updated`,
                    { headers, credentials: 'include' },
                  );
                  if (!resp.ok) break;
                  apiOk = true;
                  const data = (await resp.json()) as {
                    items?: Array<{ id?: string; title?: string }>;
                    total?: number;
                  };
                  const items = Array.isArray(data?.items) ? data.items : [];
                  if (items.length === 0) break;
                  for (const item of items) {
                    if (!item?.id || seen.has(item.id)) continue;
                    seen.add(item.id);
                    out.push({
                      id: item.id,
                      title: item.title?.trim() || undefined,
                      url: `https://chatgpt.com/c/${item.id}`,
                    });
                  }
                  offset += items.length;
                  if (typeof data.total === 'number' && offset >= data.total) break;
                  if (items.length < pageSize) break;
                }
              }
            }
          }
        } catch {
          /* fall through to DOM scraping */
        }
        return { items: out, apiOk };
      }, targetLimit)
      .catch(() => ({ items: [] as { id: string; title?: string; url?: string }[], apiOk: false }));

    // 2. Also wait for and scrape the sidebar DOM anchors (`a[href*="/c/"]`).
    if (apiResult.items.length === 0) {
      await frame
        .waitForSelector('a[href*="/c/"]', { state: 'attached', timeout: 15000 })
        .catch(() => undefined);
    }

    await frame
      .evaluate(async () => {
        const nav =
          document.querySelector('nav[aria-label="Chat history"]') || document.querySelector('nav');
        if (!nav) return;
        for (let i = 0; i < 12; i++) {
          nav.scrollTop = nav.scrollHeight;
          await new Promise(r => setTimeout(r, 200));
        }
      })
      .catch(() => undefined);

    const domScraped = await frame
      .evaluate(() => {
        const norm = (s: string | null | undefined) => (s || '').replace(/\s+/g, ' ').trim();
        const anchors = Array.from(
          document.querySelectorAll('a[href*="/c/"]'),
        ) as HTMLAnchorElement[];
        const seen = new Set<string>();
        const out: { id: string; title?: string; url?: string }[] = [];
        for (const a of anchors) {
          const href = a.getAttribute('href') || '';
          const m = href.match(/\/c\/([^/?#]+)/);
          if (!m) continue;
          const id = m[1];
          if (seen.has(id)) continue;
          seen.add(id);
          out.push({
            id,
            title: norm(a.getAttribute('aria-label') ?? a.textContent) || undefined,
            url: `https://chatgpt.com/c/${id}`,
          });
        }
        return out;
      })
      .catch(() => [] as { id: string; title?: string; url?: string }[]);

    const combined = [...apiResult.items, ...domScraped];

    if (combined.length === 0 && !apiResult.apiOk) {
      const diag = await frame
        .evaluate(() => {
          const els = Array.from(document.querySelectorAll('nav *')).slice(0, 40);
          return els
            .map(e => {
              const tag = e.tagName.toLowerCase();
              const cls = (e.getAttribute('class') || '').slice(0, 30);
              return `${tag}.${cls}`;
            })
            .filter(Boolean);
        })
        .catch(() => [] as string[]);
      throw ChatError.elementNotFound(
        'ChatGPT conversation list',
        `No /c/ history anchors found in the sidebar. Sidebar candidates: ${JSON.stringify(diag)}`,
      );
    }

    return this.finalizeThreadSummaries(combined, options);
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
      el => {
        const valueElement = el as HTMLElement & { value?: string };
        return typeof valueElement.value === 'string'
          ? valueElement.value
          : (valueElement.textContent ?? '');
      },
    );

    // If there's content in the input, clear it for a fresh start
    if (inputValue.trim()) {
      await inputElement.evaluate(
        /* istanbul ignore next */
        el => {
          const valueElement = el as HTMLElement & { value?: string };
          if (typeof valueElement.value === 'string') {
            valueElement.value = '';
          } else {
            valueElement.textContent = '';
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
   * Candidate selectors for the model switcher button.
   * The current ChatGPT UI may expose the picker either as a data-testid-backed
   * button or as a header button labelled with the current model/service name.
   */
  private static readonly MODEL_SELECTOR_CANDIDATES = [
    chatGptFeatureSelectors.modelSelectorButton,
    'button:has-text("ChatGPT")',
    'button:has-text("GPT-4o")',
    'button:has-text("GPT-4o mini")',
    'button:has-text("o3")',
    'button:has-text("o1")',
  ];

  /**
   * Maps an `ah ask` thinking level to the exact label of a ChatGPT composer
   * "Intelligence" menu item. The current UI (GPT-5.x) exposes the reasoning
   * effort as a radio list on the composer's mode dropdown:
   *   Instant · Medium · High · Extra High · Pro Extended
   * where **Pro Extended** is the Pro model at maximum effort. `deep-think` must
   * map to Pro Extended (the "Pro / Extended Thinking" mode) rather than the
   * non-Pro "Extra High" reasoning level.
   */
  private static readonly INTELLIGENCE_MODE_LABELS: Record<string, string[]> = {
    // Preferred label first; later entries are fallbacks for UI label drift.
    instant: ['Instant'],
    think: ['High', 'Medium'],
    xthink: ['Extra High', 'High'],
    'deep-think': ['Pro Extended', 'Pro'],
  };

  /**
   * Explicitly select the composer "Intelligence" / reasoning mode.
   *
   * ChatGPT persists the last-used mode across sessions, so a query that needs a
   * specific mode (e.g. `--deep-think` → Pro Extended) must set it every time or
   * it silently inherits whatever was last active.
   *
   * ChatGPT A/B-tests its composer heavily, so this must tolerate multiple UI
   * incarnations. Observed variants (add new ones here with the date first seen;
   * when an old variant hasn't been seen for a long time it can be retired):
   *
   * - **Variant A — standalone intelligence-mode button.** Observed working through
   *   2026-07-01. The mode control is a `button[aria-haspopup="menu"]` on the composer
   *   whose text is the current mode (Instant/Medium/High/Extra High/Pro Extended);
   *   opening it reveals a `role="menu"` of `role="menuitemradio"` options with
   *   `aria-checked="true"` on the active one. This is the path implemented below.
   * - **2026-07-02 note:** on this date the automation profile was served a page with
   *   NO intelligence-mode button, only a `[data-testid="model-switcher-dropdown-button"]`
   *   and "Log in"/"Sign up" links — this turned out to be the **logged-out anonymous
   *   page**, not a new signed-in variant, so no variant-B selector was added. If a
   *   genuinely new *signed-in* reasoning UI appears, add it as Variant B here with the
   *   observation date; if Variant A is later confirmed gone for good, retire it.
   *
   * When no known variant's control is present, this first checks login state and
   * raises a clear "not authenticated" error (a logged-out page is the most common
   * cause) before falling back to a generic element-not-found.
   *
   * - **Variant C — 5-step power slider (observed 2026-12-02).** The
   *   `button[aria-label="Select ChatGPT model"]` menu holds a
   *   `[data-reasoning-slider]` row whose `[data-model-picker-power-slider]`
   *   has a `role="slider"` (`aria-valuemax="4"`). The current step's label is
   *   the `aria-live` status the row names in `aria-describedby`
   *   ("Extra High, 4 of 5.", "Pro, 5 of 5.") and the `[data-effort-only]`
   *   span; the `ViewToggleEffortLabel` class read before no longer exists,
   *   which is why `--deep-think` failed on 2026-12-02 although the slider
   *   reached "Pro".
   *
   * When the requested level is not on the slider (no "Pro" step, or a locked
   * one), the highest offered step is used and a {@link CapabilityNotice} is
   * returned instead of failing: ChatGPT documents Pro as plan-restricted (not
   * on Free/Go/Plus) and quota-limited on the plans that include it (OpenAI
   * help center, "GPT-6 and other models in ChatGPT", read 2026-12-02), so the
   * notice says which, from the account's plan.
   *
   * @param frame - the Playwright frame hosting the ChatGPT UI
   * @param level - the `ah ask` thinking level (`instant`|`think`|`xthink`|`deep-think`)
   *                or a literal menu label (e.g. `"Pro Extended"`).
   * @returns a notice when the requested level was unavailable, else null
   */
  async selectIntelligenceMode(frame: Frame, level: string): Promise<CapabilityNotice | null> {
    const candidates = ChatGptAdapter.INTELLIGENCE_MODE_LABELS[level] ?? [level];
    const allKnownLabels = ['Instant', 'Medium', 'High', 'Extra High', 'Pro Extended', 'Pro'];

    // 1. Wait for the composer mode button to render (page load is flaky under load).
    const findModeButton = () =>
      frame.evaluateHandle((labels: string[]) => {
        const btns = Array.from(
          document.querySelectorAll('button[aria-haspopup="menu"]'),
        ) as HTMLElement[];
        // The composer mode button's text is one of the known mode labels, optionally
        // prefixed by a screen-reader span like "Thinking effort" or carrying
        // aria-label="Select ChatGPT model".
        return (
          btns.find(b => {
            const raw = (b.textContent || '').replace(/\s+/g, ' ').trim();
            const t = raw.replace(/^Thinking effort\s*/i, '').trim();
            const aria = (b.getAttribute('aria-label') || '').toLowerCase();
            return (
              aria.includes('select chatgpt model') ||
              aria.includes('thinking effort') ||
              labels.some(l => t === l || t.startsWith(l) || raw.endsWith(l))
            );
          }) || null
        );
      }, allKnownLabels);

    let modeButton = null as Awaited<ReturnType<typeof findModeButton>> | null;
    const deadline = Date.now() + ChatGptAdapter.MODEL_SELECTION_TIMEOUT_MS * 2;
    while (Date.now() < deadline) {
      const handle = await findModeButton();
      if (handle.asElement()) {
        modeButton = handle;
        break;
      }
      await new Promise(r => setTimeout(r, 500));
    }
    const buttonEl = modeButton?.asElement();
    if (!buttonEl) {
      // Before reporting a missing control, distinguish "logged out" from "UI changed":
      // a logged-out chatgpt.com shows the anonymous composer (no intelligence-mode
      // button, a "Log in" wall / model-switcher only), which otherwise surfaces as a
      // confusing "mode button not found". Give an actionable error instead.
      const login = await this.verifyLogin(frame).catch(() => ({ status: 'unknown' as const }));
      if (login.status === 'not_authenticated') {
        throw new ChatError(
          'ServiceError',
          'ChatGPT session is not authenticated (the page shows a login wall). ' +
            'Re-login with: ah desktop login-session --profile <profile> --service chatgpt',
          { level },
        );
      }
      throw ChatError.elementNotFound(
        'Composer intelligence-mode button',
        'button[aria-haspopup="menu"] with a mode label',
      );
    }

    // 2. If the target mode is already active, nothing to do.
    const currentText = ((await buttonEl.textContent()) || '')
      .replace(/\s+/g, ' ')
      .trim()
      .replace(/^Thinking effort\s*/i, '')
      .trim();
    if (candidates.some(c => currentText === c || currentText.startsWith(c))) {
      return null;
    }

    // 3. Open the menu and either adjust the 5-step Power slider (GPT-6 UI) or click
    //    the matching radio option (legacy UI).
    await (buttonEl as unknown as { click: () => Promise<void> }).click();
    await frame
      .waitForSelector(
        '[data-model-picker-power-slider] [data-orientation="horizontal"], [role="menu"] [role="menuitemradio"], [role="menu"] [role="menuitem"]',
        {
          state: 'visible',
          timeout: ChatGptAdapter.MODEL_SELECTION_TIMEOUT_MS,
        },
      )
      .catch(() => {
        /* fall through to the selection attempt */
      });

    let selectedLabel: string | null = null;
    const sliderTrack = await frame.$(
      '[data-model-picker-power-slider] [data-orientation="horizontal"]',
    );
    if (sliderTrack) {
      const box = await sliderTrack.boundingBox();
      if (box) {
        const sliderFractions: Record<string, number[]> = {
          instant: [0.05],
          think: [0.5, 0.28],
          xthink: [0.72, 0.5],
          'deep-think': [0.95, 0.72],
        };
        const fracs = sliderFractions[level] ?? [0.95];
        for (const frac of fracs) {
          await frame.page().mouse.click(box.x + box.width * frac, box.y + box.height / 2);
          await new Promise(r => setTimeout(r, 350));
          const labelNow = (await frame.evaluate(readChatGptPowerSlider).catch(() => null))?.label;
          if (labelNow && candidates.some(c => labelNow === c || c.startsWith(labelNow))) {
            selectedLabel = labelNow;
            break;
          }
          if (labelNow) {
            selectedLabel = labelNow;
          }
        }
        const state = await frame.evaluate(readChatGptPowerSlider).catch(() => null);
        await frame
          .page()
          .keyboard.press('Escape')
          .catch(() => {});
        // The slider moved, but not to the requested level: the account does
        // not offer it right now. Keep the step reached (the highest offered
        // when the top was requested) and report it.
        if (
          selectedLabel &&
          !candidates.some(c => selectedLabel === c || c.startsWith(selectedLabel as string))
        ) {
          const account = await this.detectAccount(frame);
          return chatGptLevelFallbackNotice(level, candidates[0], selectedLabel, {
            plan: account?.plan,
            locked: state?.locked === true,
          });
        }
      }
    }

    if (!selectedLabel) {
      selectedLabel = await frame.evaluate((labels: string[]) => {
        const items = Array.from(
          document.querySelectorAll('[role="menuitemradio"], [role="menuitem"], [role="option"]'),
        ) as HTMLElement[];
        for (const label of labels) {
          const item = items.find(el => {
            const raw = (el.textContent || '').replace(/\s+/g, ' ').trim();
            const t = raw.replace(/^Thinking effort\s*/i, '').trim();
            return t === label || t.startsWith(label) || raw.includes(label);
          });
          if (item) {
            item.click();
            return label;
          }
        }
        return null;
      }, candidates);
    }

    if (!selectedLabel && !sliderTrack) {
      // Radio-menu UI without the requested level: take the highest level
      // offered below it and report the fallback, rather than failing.
      const lower = ['Pro Extended', 'Pro', 'Extra High', 'High', 'Medium', 'Instant'];
      const from = Math.max(
        0,
        lower.findIndex(l => candidates.includes(l)),
      );
      const fallback = await frame.evaluate(
        (labels: string[]) => {
          const items = Array.from(
            document.querySelectorAll('[role="menuitemradio"]'),
          ) as HTMLElement[];
          for (const label of labels) {
            const item = items.find(
              el => (el.textContent || '').replace(/\s+/g, ' ').trim() === label,
            );
            if (item && item.getAttribute('aria-disabled') !== 'true') {
              item.click();
              return label;
            }
          }
          return null;
        },
        lower.slice(from + 1),
      );
      if (fallback) {
        const account = await this.detectAccount(frame);
        return chatGptLevelFallbackNotice(level, candidates[0], fallback, {
          plan: account?.plan,
        });
      }
    }

    if (!selectedLabel) {
      await frame
        .page()
        .keyboard.press('Escape')
        .catch(() => {});
      throw ChatError.elementNotFound(
        `Intelligence mode option for "${level}"`,
        `power slider or menuitemradio matching ${candidates.join(' | ')}`,
      );
    }

    // 4. Confirm the button now reflects the selected mode (best-effort).
    if (sliderTrack) {
      return null;
    }
    await new Promise(r => setTimeout(r, 600));
    const after = ((await buttonEl.textContent().catch(() => '')) || '')
      .replace(/\s+/g, ' ')
      .trim()
      .replace(/^Thinking effort\s*/i, '')
      .trim();
    if (!candidates.some(c => after === c || after.startsWith(c))) {
      // Not fatal — the click registered — but log so mismatches are visible.
      console.error(
        `[chatgpt] selectIntelligenceMode: requested "${selectedLabel}" but button shows "${after}"`,
      );
    }
    return null;
  }

  /**
   * The signed-in account's e-mail and plan (`account.planType`: `free`,
   * `plus`, `pro`, `promax`, …) from chatgpt.com's `/api/auth/session`.
   * Observed 2026-12-02: profiles named after one account were signed in to
   * another, so the plan is read from the page, never inferred from the name.
   */
  override async detectAccount(frame: Frame): Promise<{ email?: string; plan?: string } | null> {
    return frame
      .evaluate(async () => {
        const res = await fetch('/api/auth/session', { credentials: 'include' });
        if (!res.ok) return null;
        const session = (await res.json()) as {
          user?: { email?: string };
          account?: { planType?: string };
        };
        const email = session.user?.email;
        const plan = session.account?.planType;
        return email || plan ? { email, plan } : null;
      })
      .catch(() => null);
  }

  /**
   * Open the composer plus menu and wait for the Radix tools menu to become visible.
   */
  private async openComposerPlusMenu(frame: Frame): Promise<boolean> {
    const composerPlusButton = await frame.$(chatGptFeatureSelectors.composerPlusButton);
    if (!composerPlusButton || !(await composerPlusButton.isVisible())) {
      return false;
    }

    const hasPopup = await composerPlusButton.getAttribute('aria-haspopup');
    if (hasPopup !== 'menu') {
      return false;
    }

    const expanded = await composerPlusButton.getAttribute('aria-expanded');
    if (expanded !== 'true') {
      await composerPlusButton.click();
    }

    try {
      await frame.waitForSelector(chatGptFeatureSelectors.researchToggle, {
        state: 'visible',
        timeout: 5000,
      });
      return true;
    } catch {
      return false;
    }
  }

  /**
   * Find the deep research menu item, opening the composer plus menu if needed.
   */
  private async findDeepResearchMenuItem(frame: Frame) {
    const existingMenuItem = await frame.$(chatGptFeatureSelectors.researchToggle);
    if (existingMenuItem && (await existingMenuItem.isVisible())) {
      return existingMenuItem;
    }

    const menuOpened = await this.openComposerPlusMenu(frame);
    if (!menuOpened) {
      return null;
    }

    const menuItem = await frame.$(chatGptFeatureSelectors.researchToggle);
    if (menuItem && (await menuItem.isVisible())) {
      return menuItem;
    }

    return null;
  }

  /**
   * Find the model selector button in the current UI shell.
   */
  private async findModelSelectorButton(frame: Frame) {
    for (const selector of ChatGptAdapter.MODEL_SELECTOR_CANDIDATES) {
      try {
        const element = await frame.$(selector);
        if (element && (await element.isVisible())) {
          return element;
        }
      } catch {
        continue;
      }
    }
    return null;
  }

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
    const modelSelectorButton = await this.findModelSelectorButton(frame);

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
    const modelSelectorButton = await this.findModelSelectorButton(frame);
    if (!modelSelectorButton) {
      throw ChatError.elementNotFound(
        'Model selector button',
        ChatGptAdapter.MODEL_SELECTOR_CANDIDATES.join(', '),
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
    const currentUrl = frame.url();
    if (currentUrl.includes('/deep-research')) {
      return true;
    }
    // Since 2026-12 Deep research is an app mention inserted into the
    // composer (`span[app-mention-name="deep-research"]`), not a toggle.
    if (
      await frame
        .$(ChatGptAdapter.DEEP_RESEARCH_MENTION)
        .then(el => el !== null)
        .catch(() => false)
    ) {
      return true;
    }

    const menuItem = await this.findDeepResearchMenuItem(frame);
    if (!menuItem) {
      return false;
    }

    const ariaChecked = await menuItem.getAttribute('aria-checked');
    if (ariaChecked !== null) {
      return ariaChecked === 'true';
    }
    return false;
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
    // Check current state - if already in desired state, no-op
    const currentState = await this.isDeepResearchEnabled(frame);
    if (currentState === enabled) return;

    const page = frame.page();

    // Strategy 1: Direct research toggle button (aria-pressed toggle)
    const researchToggle = await frame.$(chatGptFeatureSelectors.researchToggle);
    if (researchToggle && (await researchToggle.isVisible())) {
      await researchToggle.click();
      return;
    }

    // Strategy 0 (observed 2026-12-02): "Add files and more" opens a list of
    // plain buttons; "Deep research — Get a detailed report" inserts an app
    // mention (`$deep-research`) into the composer. The prompt is then typed
    // after the mention. Fresh locators are used throughout: the composer
    // re-renders when the list opens, which detached the element handles of
    // the older strategies ("Element is not attached to the DOM").
    if (await this.insertDeepResearchMention(frame)) {
      return;
    }

    // Strategy 2 (current UI, 2026-03): Click the composer-btn button
    // (aria-label="Add files and more") in the prompt area, then select
    // "Deep research" from the popup menu.
    const composerBtn = await frame.$(
      'button.composer-btn[aria-label="Add files and more"], button[aria-label="Add files and more"]',
    );
    if (composerBtn && (await composerBtn.isVisible())) {
      await composerBtn.click();
      await page.waitForTimeout(1000);

      // The popup (2026-03) is a .popover container with __menu-item children;
      // since 2026-12-02 it is a mention-style list
      // (`[data-mention-section-items]` / `[data-mention-list-scroll-area]`) of
      // plain `<button>`s whose text is "<name><description>", e.g. "Deep
      // research" + "Get a detailed report". Buttons embed <style> blocks, so
      // match on innerText (rendered text), never textContent.
      const found = await frame.evaluate(() => {
        const roots = Array.from(
          document.querySelectorAll(
            '.popover[data-state="open"], [data-radix-popper-content-wrapper] .popover, ' +
              '[data-mention-section-items], [data-mention-list-scroll-area]',
          ),
        );
        for (const root of roots) {
          const items = root.querySelectorAll(
            '.__menu-item, [class*="menu-item"], button, [role^="menuitem"]',
          );
          for (const item of Array.from(items) as HTMLElement[]) {
            const text = (item.innerText || '').trim().toLowerCase();
            if (text.startsWith('deep research')) {
              item.click();
              return true;
            }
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

    // Strategy 3 (older UI): Open model selector dropdown and look for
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

    // A temporary chat (`--incognito`) does not offer Deep research at all
    // (observed 2026-12-02: the "+" menu of `/?temporary-chat=true` lists
    // Web search and the apps but no "Deep research", while the same
    // account's normal chat lists it). That is a typed outcome, not a
    // selector failure, and it is not silently worked around by leaving the
    // temporary chat the user asked for.
    if (/[?&]temporary-chat=true/.test(frame.url())) {
      throw ChatError.capabilityUnavailable({
        capability: 'deep-research',
        requested: 'Deep research',
        reason: 'not_offered',
        message:
          'ChatGPT does not offer Deep research in a temporary chat; run without ' +
          '--incognito (--incognito=no) to use it',
      });
    }
    const account = await this.detectAccount(frame);
    throw ChatError.capabilityUnavailable({
      capability: 'deep-research',
      requested: 'Deep research',
      reason: account?.plan === 'free' ? 'not_offered' : 'quota_exhausted',
      message:
        `ChatGPT offers no Deep research option on this account right now` +
        (account?.plan ? ` (plan ${account.plan})` : '') +
        ' (checked the composer "+" menu and the model selector)',
    });
  }

  /** The composer's Deep research app mention (2026-12-02). */
  private static readonly DEEP_RESEARCH_MENTION =
    '[contenteditable="true"] [app-mention-name="deep-research"]';

  /**
   * Insert the Deep research app mention through the "Add files and more"
   * list and leave the caret after it, so the prompt is typed behind it.
   *
   * @returns true when the mention is in the composer
   */
  private async insertDeepResearchMention(frame: Frame): Promise<boolean> {
    try {
      const plus = frame.locator('button[aria-label="Add files and more"]').first();
      // The composer is rendered by now (submitPrompt and newChat wait for
      // it), so a short wait tells a page without this control quickly.
      await plus.waitFor({ state: 'visible', timeout: 5000 });
      await plus.click();
      const item = frame
        .locator('[data-mention-section-items] button, [data-mention-list-scroll-area] button')
        .filter({ hasText: /^\s*Deep research/i })
        .first();
      await item.waitFor({ state: 'visible', timeout: 5000 });
      await item.click();
      await frame.waitForSelector(ChatGptAdapter.DEEP_RESEARCH_MENTION, { timeout: 8000 });
    } catch {
      await frame
        .page()
        .keyboard.press('Escape')
        .catch(() => undefined);
      return false;
    }
    // Caret to the end of the composer, behind the mention.
    await frame
      .evaluate(() => {
        const editor = document.querySelector(
          '[contenteditable="true"][role="textbox"]',
        ) as HTMLElement | null;
        if (!editor) return;
        editor.focus();
        const range = document.createRange();
        range.selectNodeContents(editor);
        range.collapse(false);
        const selection = window.getSelection();
        selection?.removeAllRanges();
        selection?.addRange(range);
      })
      .catch(() => undefined);
    return true;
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
    adapterTrace(
      'chatgpt',
      `deep research mention in composer: ${await frame
        .$(ChatGptAdapter.DEEP_RESEARCH_MENTION)
        .then(el => el !== null)
        .catch(() => false)} (url ${new URL(frame.url()).pathname})`,
    );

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

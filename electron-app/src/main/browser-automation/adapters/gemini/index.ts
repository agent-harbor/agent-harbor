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

  /** Gemini conversations live at `/app/{id}`. */
  protected conversationUrlSegment(): string {
    return 'app';
  }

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
   * Prompts longer than this are pasted (and become a "Pasted text" file
   * attachment) rather than typed into the composer. Typing a huge buffer
   * character-by-character into the Quill contenteditable is prohibitively slow,
   * and a huge inline message would also blow the model context; attaching lets
   * Gemini ingest the document. ~12k chars is well under the composer's
   * practical limit while still catching real "review this file" payloads.
   */
  private static readonly LARGE_PROMPT_PASTE_THRESHOLD = 12000;

  /** Timeout for locating/selecting a menu control (ms). */
  private static readonly MODE_SELECTION_TIMEOUT_MS = 8000;

  /**
   * Select the Gemini reasoning "thinking level" before submitting. The mode
   * picker button (showing the current model, e.g. "Pro") opens a menu whose
   * bottom row, "Thinking level", opens a submenu of `<gem-menu-item>` options:
   * Standard, Extended, Deep Think. Gemini persists the last-used level, so the
   * requested one is selected explicitly on every submit.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param level - `ah ask` thinking level (`instant`|`think`|`xthink`|`deep-think`)
   *   or a literal submenu label ("Standard"|"Extended"|"Deep Think").
   */
  async selectThinkingLevel(frame: Frame, level: string): Promise<void> {
    const target = GeminiAdapter.THINKING_LEVEL_LABELS[level] ?? level;

    // 1. Open the mode picker menu. The composer can take a few seconds to render
    // after navigation/upload under load, so wait for the button rather than probing
    // once (a single `frame.$` races the page and intermittently throws not-found).
    await frame
      .waitForSelector(
        `${geminiModeSelectors.modeButton}, ${geminiModeSelectors.modeButtonFallback}`,
        { state: 'visible', timeout: GeminiAdapter.MODE_SELECTION_TIMEOUT_MS * 2 },
      )
      .catch(() => undefined);
    const modeButton =
      (await frame.$(geminiModeSelectors.modeButton)) ??
      (await frame.$(geminiModeSelectors.modeButtonFallback));
    if (!modeButton) {
      throw ChatError.elementNotFound('Gemini mode picker button', geminiModeSelectors.modeButton);
    }
    await modeButton.click();

    // 1b. Deep Think is only offered when the outer MODEL is Pro — if the model is on
    // a Flash tier (e.g. after a Pro rate-limit forced a downgrade), the Thinking-level
    // submenu drops Deep Think. So when targeting Deep Think, select the Pro model
    // first (unless it is already current), then re-open the menu.
    if (/deep think/i.test(target)) {
      await frame
        .waitForSelector(geminiModeSelectors.menuItemRole, {
          state: 'visible',
          timeout: GeminiAdapter.MODE_SELECTION_TIMEOUT_MS,
        })
        .catch(() => undefined);
      const currentText = ((await modeButton.textContent().catch(() => '')) || '')
        .replace(/\s+/g, ' ')
        .trim();
      if (!/\bpro\b/i.test(currentText)) {
        const pickedPro = await frame.evaluate(sel => {
          const items = Array.from(document.querySelectorAll(sel)) as HTMLElement[];
          const norm = (e: Element) => (e.textContent || '').replace(/\s+/g, ' ').trim();
          // The Pro model row contains "Pro" but is not a Flash row, the "Thinking
          // level" trigger, or a thinking-level option.
          const pro = items.find(e => {
            const t = norm(e);
            return (
              /\bpro\b/i.test(t) && !/flash|thinking level|deep think|standard|extended/i.test(t)
            );
          });
          if (!pro) return false;
          if (pro.getAttribute('aria-disabled') === 'true' || pro.hasAttribute('disabled')) {
            return 'disabled';
          }
          (pro.closest('[role="menuitem"],button') ?? pro).dispatchEvent(
            new MouseEvent('click', { bubbles: true }),
          );
          return true;
        }, geminiModeSelectors.menuItemRole);
        if (pickedPro === 'disabled') {
          await frame
            .page()
            .keyboard.press('Escape')
            .catch(() => undefined);
          throw new ChatError(
            'ServiceError',
            'Gemini Deep Think requires the Pro model, which is currently rate-limited ' +
              '(the mode menu shows "Limit resets …"). Retry after the limit resets.',
            { level, target },
          );
        }
        // Re-open the mode menu after the model switch (the click may close it).
        await new Promise(r => setTimeout(r, 500));
        const reopen =
          (await frame.$(geminiModeSelectors.modeButton)) ??
          (await frame.$(geminiModeSelectors.modeButtonFallback));
        await reopen?.click().catch(() => undefined);
      }
    }

    // 2. Click the "Thinking level" row to open the submenu.
    await frame
      .waitForSelector(geminiModeSelectors.menuItemRole, {
        state: 'visible',
        timeout: GeminiAdapter.MODE_SELECTION_TIMEOUT_MS,
      })
      .catch(() => undefined);
    const openedSub = await frame.evaluate(
      ({ sel, text }) => {
        const items = Array.from(document.querySelectorAll(sel)) as HTMLElement[];
        const row = items.find(el =>
          (el.textContent || '').replace(/\s+/g, ' ').trim().startsWith(text),
        );
        if (!row) return false;
        (row.closest('[role="menuitem"],button') ?? row).dispatchEvent(
          new MouseEvent('click', { bubbles: true }),
        );
        return true;
      },
      {
        sel: geminiModeSelectors.menuItemRole,
        text: geminiModeSelectors.thinkingLevelMenuItemText,
      },
    );
    if (!openedSub) {
      await frame
        .page()
        .keyboard.press('Escape')
        .catch(() => undefined);
      throw ChatError.elementNotFound(
        'Gemini "Thinking level" menu item',
        'menuitem text="Thinking level"',
      );
    }

    // 3. Click the target level option (Standard / Extended / Deep Think). The
    // submenu can render lazily (and sometimes only opens on hover), so poll for the
    // option for a few seconds, re-triggering the "Thinking level" row each attempt,
    // rather than checking once after a fixed delay.
    let clicked = false;
    const optDeadline = Date.now() + GeminiAdapter.MODE_SELECTION_TIMEOUT_MS;
    while (Date.now() < optDeadline && !clicked) {
      await new Promise(r => setTimeout(r, 400));
      clicked = await frame.evaluate(
        ({ sel, label, rowText }) => {
          const items = Array.from(document.querySelectorAll(sel)) as HTMLElement[];
          const norm = (el: Element) => (el.textContent || '').replace(/\s+/g, ' ').trim();
          const opt = items.find(el => norm(el).startsWith(label));
          if (opt) {
            opt.dispatchEvent(new MouseEvent('click', { bubbles: true }));
            return true;
          }
          // Submenu not open yet — re-trigger the "Thinking level" row (hover + click).
          const row = items.find(el => norm(el).startsWith(rowText));
          if (row) {
            const target = row.closest('[role="menuitem"],button') ?? row;
            target.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
            target.dispatchEvent(new MouseEvent('click', { bubbles: true }));
          }
          return false;
        },
        {
          sel: geminiModeSelectors.menuItemRole,
          label: target,
          rowText: geminiModeSelectors.thinkingLevelMenuItemText,
        },
      );
    }
    if (!clicked) {
      // Distinguish "option genuinely unavailable" (e.g. Deep Think requires Pro, and
      // Pro is rate-limited → the option is removed from the submenu and the model rows
      // show a "Limit resets …" label) from a real selector/timing bug. This is a
      // usage-quota condition, not a broken adapter.
      const diag = await frame
        .evaluate(sel => {
          const items = Array.from(document.querySelectorAll(sel)) as HTMLElement[];
          const norm = (e: Element) => (e.textContent || '').replace(/\s+/g, ' ').trim();
          const labels = items.map(norm).filter(Boolean);
          return {
            submenuOpen: labels.some(t => /^(standard|extended)\b/i.test(t)),
            limited: labels.some(t => /limit resets/i.test(t)),
          };
        }, geminiModeSelectors.menuItemRole)
        .catch(() => ({ submenuOpen: false, limited: false }));
      await frame
        .page()
        .keyboard.press('Escape')
        .catch(() => undefined);
      if (diag.submenuOpen && (diag.limited || /deep think/i.test(target))) {
        throw new ChatError(
          'ServiceError',
          `Gemini "${target}" thinking level is currently unavailable — the account has ` +
            `hit its usage limit for the required model (the mode menu shows "Limit ` +
            `resets …"). Retry after the limit resets, or use a lower thinking level.`,
          { level, target },
        );
      }
      throw ChatError.elementNotFound(
        `Gemini thinking-level option for "${level}"`,
        `menuitem text^="${target}"`,
      );
    }
    // Close the menu so it doesn't overlap the composer.
    await frame
      .page()
      .keyboard.press('Escape')
      .catch(() => undefined);
    await new Promise(r => setTimeout(r, 400));
  }

  /**
   * Maps `ah ask` thinking levels to Gemini "Thinking level" submenu labels.
   * `deep-think` selects Deep Think (max parallel reasoning, requires an
   * eligible subscription); lighter levels map to Standard/Extended.
   */
  private static readonly THINKING_LEVEL_LABELS: Record<string, string> = {
    'deep-think': 'Deep Think',
    xthink: 'Deep Think',
    think: 'Extended',
    instant: 'Standard',
  };

  /**
   * Upload a large buffer to Gemini as a real file attachment. Gemini does not
   * reliably convert a synthetic paste into an attachment, so we write the text
   * to a temp `.md` file and drive the composer's "Upload & tools" → "Upload
   * files" picker (intercepting the file chooser, or setting the hidden
   * `<input type=file>` directly), then wait for the attachment chip to settle.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param text - The content to attach
   */
  private async uploadTextAsFile(frame: Frame, text: string): Promise<void> {
    const fs = await import('node:fs');
    const os = await import('node:os');
    const path = await import('node:path');
    const tmpPath = path.join(
      os.tmpdir(),
      `ah-gemini-upload-${Date.now()}-${Math.floor(process.hrtime()[1] % 1e6)}.md`,
    );
    fs.writeFileSync(tmpPath, text, 'utf8');

    const page = frame.page();
    try {
      // First choice: a Playwright-interceptable file chooser. Gemini's "Upload
      // files" item usually opens a native/File-System-Access dialog that does
      // NOT surface as a Playwright 'filechooser' event, so this often times out
      // — we fall through to a synthetic drag-drop, which the composer's drop
      // zone accepts without any OS dialog.
      let attached = false;
      const plus = await frame.$('button[aria-label*="upload" i], button[aria-label*="add" i]');
      if (plus) {
        const viaChooser = await Promise.all([
          page
            .waitForEvent('filechooser', { timeout: 4000 })
            .then(async c => {
              await c.setFiles(tmpPath);
              return true;
            })
            .catch(() => false),
          (async () => {
            await plus.click();
            await page.waitForTimeout(400);
            const fileInput = await frame.$('input[type="file"]');
            if (fileInput) {
              await fileInput.setInputFiles(tmpPath).catch(() => undefined);
              return;
            }
            await frame.evaluate(() => {
              const items = Array.from(
                document.querySelectorAll('[role="menuitem"], gem-menu-item, button'),
              ) as HTMLElement[];
              const it = items.find(e =>
                /^upload files/i.test((e.textContent || '').replace(/\s+/g, ' ').trim()),
              );
              (it ?? undefined)?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
            });
          })(),
        ]);
        attached = viaChooser[0] === true;
        // Close any lingering menu before trying the drop fallback.
        await page.keyboard.press('Escape').catch(() => undefined);
      }

      // Fallback: synthetic drag-drop of a real File onto the composer. Gemini's
      // dropzone reads dataTransfer.files, so we hand it a File built in-page.
      if (!attached) {
        const builder = this.inputSelector() as SelectorBuilder;
        const input = await builder.waitOn(frame);
        await input.evaluate((el, payload) => {
          const elem = el as Element;
          const target = (elem.closest('[data-node-type], form, main') as HTMLElement) || elem;
          const dt = new DataTransfer();
          const file = new File([payload as string], 'review.md', { type: 'text/markdown' });
          dt.items.add(file);
          for (const type of ['dragenter', 'dragover', 'drop']) {
            target.dispatchEvent(
              new DragEvent(type, { dataTransfer: dt, bubbles: true, cancelable: true }),
            );
          }
        }, text);
      }

      // Wait for the attachment chip to appear and the upload spinner to clear.
      const attachDeadline = Date.now() + 60000;
      const attachmentSelector =
        '[data-test-id*="file"], [class*="file-preview"], [class*="attachment"], ' +
        'uploader-file-preview, button[aria-label*="Remove" i]';
      while (Date.now() < attachDeadline) {
        const ok = await frame
          .evaluate(sel => !!document.querySelector(sel), attachmentSelector)
          .catch(() => false);
        if (ok) {
          attached = true;
          break;
        }
        await page.waitForTimeout(500);
      }
      if (!attached) {
        throw ChatError.elementNotFound('Gemini upload attachment chip', attachmentSelector);
      }
      // Let the upload/processing finish before we send.
      await page.waitForTimeout(3000);
    } finally {
      try {
        fs.unlinkSync(tmpPath);
      } catch {
        /* ignore */
      }
    }
  }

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

    // Step 0: Select the reasoning mode (thinking level). Gemini persists the
    // last-used thinking level, so the requested one (e.g. `deep-think` →
    // "Deep Think") must be selected explicitly on every submit.
    if (options?.mode) {
      await this.selectThinkingLevel(frame, options.mode);
    }

    // Step 1: Put the prompt into the composer. A very large prompt won't fit in
    // the composer (and would blow the model context), so upload it as a real
    // file — unlike ChatGPT, Gemini does NOT reliably turn a synthetic paste into
    // an attachment (the buffer is silently dropped), so we write the bulk to a
    // temp file and drive the "Upload files" picker. A short instruction is then
    // typed as the actual message referencing the attached document.
    if (prompt.length > GeminiAdapter.LARGE_PROMPT_PASTE_THRESHOLD) {
      const sep = prompt.indexOf('\n\n');
      const lead = sep > 0 ? prompt.slice(0, sep).trim() : '';
      const body = sep > 0 ? prompt.slice(sep + 2) : prompt;
      const useLead =
        lead.length > 0 &&
        lead.length <= 1000 &&
        body.length > GeminiAdapter.LARGE_PROMPT_PASTE_THRESHOLD;
      await this.uploadTextAsFile(frame, useLead ? body : prompt);
      await this.typeIntoInput(
        frame,
        useLead
          ? lead
          : 'Please review the attached document thoroughly and report your findings in detail.',
      );
    } else {
      await this.typeIntoInput(frame, prompt);
    }

    // Step 2: Click the send button, fall back to pressing Enter.
    try {
      await this.clickSubmit(frame);
    } catch {
      await frame.page().keyboard.press('Enter');
    }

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
    // "Patient" mode: for Deep Research OR the Deep Think reasoning level, the
    // model spends minutes reasoning before ANY answer text renders (the final
    // `.markdown-main-panel` stays empty during "Refining the draft…"), and then
    // streams the answer with multi-second gaps. A short grace/stability window
    // would give up before the answer appears or cut it off mid-stream, so we
    // wait the full timeout for the first token and use a long stability window.
    const patient = options?.deepResearch === true || /deep/i.test(options?.mode ?? '');
    const stabilityThresholdMs = patient ? 30000 : 2000;
    const maxWaitForResponseMs = patient ? timeout : Math.min(timeout, 30000);

    while (Date.now() - startTime < timeout) {
      const content = await this.extractLastResponseContent(frame);

      // Deep Think runs asynchronously: Gemini parks a placeholder ("I'm on it.
      // Responses with Deep Think can take some time… Generating your response…
      // Check back later") and streams the real answer minutes later, after the
      // Stop button has already disappeared. Treat the placeholder as "still
      // pending" so the poll keeps waiting for the real answer instead of
      // settling on the placeholder.
      const pending =
        patient &&
        /check back later|generating your response|responses with deep think can take|deep think can take some time|^i'?m on it/i.test(
          content,
        );

      if (content && content !== prompt && !prompt.startsWith(content) && !pending) {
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
      // The current Gemini UI renders each MODEL turn as a custom
      // `<model-response>` element whose rendered markdown lives in
      // `.markdown-main-panel`. The USER turn renders separately (in
      // `<user-query>` / `.query-text`), and the composer footer carries a fixed
      // "Gemini is AI and can make mistakes…" disclaimer. We must extract ONLY
      // the model turn — never the user echo or the disclaimer — otherwise the
      // streaming poll settles on chrome text before the answer renders.
      //
      // Scope every query to the last <model-response>; if none exists yet the
      // answer hasn't started, so return '' and let the caller keep polling.
      const responses = document.querySelectorAll('model-response, .model-response');
      if (responses.length > 0) {
        const last = responses[responses.length - 1];
        const inner =
          last.querySelector('.markdown-main-panel') ||
          last.querySelector('[class*="markdown"]') ||
          last.querySelector('message-content') ||
          last;
        const text = inner.textContent?.replace(/\s+\n/g, '\n').trim();
        if (text) return text;
      }

      // Fallback for a legacy/alternate UI incarnation that marks the model turn with
      // `[data-message-role="model"]` rather than a `<model-response>` element. Scoped
      // to that attribute (never a broad markdown/paragraph sweep) so it still cannot
      // pick up the composer footer disclaimer or the echoed user prompt.
      const roleTurns = document.querySelectorAll('[data-message-role="model"]');
      if (roleTurns.length > 0) {
        const last = roleTurns[roleTurns.length - 1];
        const text = last.textContent?.replace(/\s+\n/g, '\n').trim();
        if (text) return text;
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
   * Expand the Gemini left "side panel" so the recent-conversation list is in
   * the DOM. Gemini collapses the panel by default (and on narrow/headless
   * widths), rendering an empty history until the hamburger "Main menu" button
   * is clicked. Idempotent and best-effort — if the panel is already open (the
   * conversation list is present) we do nothing.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   */
  protected async revealHistorySidebar(frame: Frame): Promise<void> {
    // "Open" for scraping purposes means the recent-conversation rows are in
    // the DOM — the rail may still carry a `collapsed` class (hover-expand)
    // while the pinned Recents list is rendered, so we key off the rows only.
    const isOpen = () =>
      frame
        .evaluate(
          () =>
            !!document.querySelector(
              'a[href*="/app/"], [data-test-id="conversation"], .conversation-items-container',
            ),
        )
        .catch(() => false);

    if (await isOpen()) {
      return;
    }

    // Gemini's left rail is collapsed by default and renders the recent
    // conversation list only after (a) the rail is expanded via the "Open
    // sidebar" control and (b) the "Recents" section is toggled open. The exact
    // aria-labels have drifted across revisions, so match by keyword. Both
    // clicks are retried (a click can land before Angular wires the handler).
    // Use a REAL Playwright click (full pointer-event sequence) — Angular
    // Material's ripple/click handlers ignore a synthetic dispatched MouseEvent,
    // so `.dispatchEvent(new MouseEvent('click'))` silently no-ops on the rail.
    const clickButtonMatching = async (keywords: string[]): Promise<boolean> => {
      const handles = await frame
        .$$('button[aria-label], [role="button"][aria-label]')
        .catch(() => []);
      for (const h of handles) {
        const label = ((await h.getAttribute('aria-label').catch(() => '')) || '')
          .trim()
          .toLowerCase();
        if (keywords.some(k => label.includes(k))) {
          // `force` skips Playwright actionability (visible/stable) checks: the
          // automation window renders offscreen, so those checks otherwise time
          // out and the click never fires.
          await h.scrollIntoViewIfNeeded({ timeout: 2000 }).catch(() => undefined);
          await h.click({ force: true, timeout: 3000 }).catch(() => undefined);
          return true;
        }
      }
      return false;
    };

    for (let attempt = 0; attempt < 4; attempt++) {
      // Expand the rail if still collapsed.
      const stillCollapsed = await frame
        .evaluate(() => !!document.querySelector('.sidenav-with-history-container.collapsed'))
        .catch(() => false);
      if (stillCollapsed) {
        await clickButtonMatching(['open sidebar', 'expand', 'main menu']);
        await new Promise(r => setTimeout(r, 700));
      }

      // Ensure the "Recents" section is expanded so its conversations render.
      // "Toggle Recents" flips state, so only click when no conversations show.
      const hasConversations = await frame
        .evaluate(
          () =>
            !!document.querySelector(
              'a[href*="/app/"], [data-test-id="conversation"], .conversation-items-container',
            ),
        )
        .catch(() => false);
      if (!hasConversations) {
        await clickButtonMatching(['toggle recents', 'recents', 'show more']);
        await frame
          .waitForSelector(
            '.conversation-items-container, [data-test-id="conversation"], a[href*="/app/"]',
            { state: 'attached', timeout: 6000 },
          )
          .catch(() => undefined);
      }

      if (await isOpen()) {
        return;
      }
      await new Promise(r => setTimeout(r, 700));
    }
  }

  /**
   * Enumerate existing Gemini conversation threads from the side panel.
   *
   * Backs `ah threads list --service gemini`. The current Gemini UI does not
   * render conversation items as plain `<a href="/app/{id}">` anchors, so the
   * base anchor-scraping `listChats` finds nothing; instead each item is a
   * `.conversation` / `[data-test-id="conversation"]` element whose conversation
   * id (`c_…`) is embedded in a `jslog` / `data-*` attribute. This scrapes those
   * items directly. On an empty result it raises a diagnostic error listing
   * candidate sidebar elements rather than silently returning `[]`.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param options - Optional listing options (`limit`)
   */
  async listThreads(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    await this.revealHistorySidebar(frame).catch(() => undefined);

    const scraped = await frame.evaluate(() => {
      const CONV_ID = /\bc_[a-zA-Z0-9]+/;
      const norm = (s: string | null | undefined) => (s || '').replace(/\s+/g, ' ').trim();

      // Find candidate conversation rows across UI revisions.
      const rows = Array.from(
        document.querySelectorAll(
          'a[href*="/app/"], [data-test-id="conversation"], div.conversation, ' +
            '[role="listitem"] .conversation-title, .conversation-items-container',
        ),
      ) as HTMLElement[];

      const seen = new Set<string>();
      const out: { id: string; title?: string; url?: string }[] = [];

      const idFromElement = (el: HTMLElement): string | undefined => {
        // 1. Anchor href (best case).
        const anchor =
          (el.tagName === 'A' ? (el as HTMLAnchorElement) : null) ??
          (el.querySelector('a[href*="/app/"]') as HTMLAnchorElement | null) ??
          (el.closest('a[href*="/app/"]') as HTMLAnchorElement | null);
        const href = anchor?.getAttribute('href') || '';
        const hrefMatch = href.match(/\/app\/([^/?#]+)/);
        if (hrefMatch) return hrefMatch[1];

        // 2. Any attribute on the element or an ancestor carrying a `c_…` id
        //    (Gemini encodes it in `jslog`, `data-conversation-id`, `id`, …).
        for (let node: HTMLElement | null = el; node; node = node.parentElement) {
          for (const attr of Array.from(node.attributes)) {
            const m = attr.value.match(CONV_ID);
            if (m) return m[0];
          }
        }
        return undefined;
      };

      const titleFromElement = (el: HTMLElement): string | undefined => {
        const titleEl = el.matches('.conversation-title')
          ? el
          : el.querySelector('.conversation-title');
        return norm(titleEl?.textContent ?? el.getAttribute('aria-label') ?? el.textContent);
      };

      for (const row of rows) {
        const id = idFromElement(row);
        if (!id || seen.has(id)) continue;
        seen.add(id);
        out.push({
          id,
          title: titleFromElement(row) || undefined,
          url: `https://gemini.google.com/app/${id}`,
        });
      }
      return out;
    });

    if (scraped.length === 0) {
      const diag = await frame
        .evaluate(() => {
          const collapsed = !!document.querySelector('.sidenav-with-history-container.collapsed');
          const appHrefs = (
            Array.from(document.querySelectorAll('a[href*="/app/"]')) as HTMLAnchorElement[]
          )
            .slice(0, 5)
            .map(a => a.getAttribute('href'));
          const convCounts = {
            dataTestConversation: document.querySelectorAll('[data-test-id="conversation"]').length,
            conversationClass: document.querySelectorAll('.conversation').length,
            itemsContainer: document.querySelectorAll('.conversation-items-container').length,
            conversationsContainer: document.querySelectorAll('.conversations-container').length,
          };
          return { collapsed, appHrefs, convCounts };
        })
        .catch(() => ({ collapsed: null, appHrefs: [], convCounts: {} }));
      throw ChatError.elementNotFound(
        'Gemini conversation list',
        `No conversation rows found in the side panel (collapsed=${diag.collapsed}, ` +
          `counts=${JSON.stringify(diag.convCounts)}, hrefs=${JSON.stringify(diag.appHrefs)}). ` +
          `The Recents sidebar may not have expanded.`,
      );
    }

    const chats: ChatSummary[] = scraped.map(s => ({ id: s.id, title: s.title, url: s.url }));
    if (options?.limit !== undefined && options.limit >= 0) {
      return chats.slice(0, options.limit);
    }
    return chats;
  }

  /**
   * Open an existing Gemini conversation via the SPA rather than a cold
   * direct-URL load.
   *
   * Navigating straight to `/app/{id}` in a freshly-opened automation tab races
   * Gemini's app bootstrap: the history fetch loses the race and the UI settles
   * on its empty "zero-state" (a new-chat landing) instead of the thread. So we
   * open the app home, reveal the Recents sidebar (which lists threads as
   * `<a href="/app/{id}">` anchors), and click the matching anchor — the
   * Angular router then loads the conversation the same way a human click does.
   * Falls back to a direct navigation if the thread isn't in the sidebar.
   *
   * @param frame - The Playwright Frame to navigate
   * @param conversationId - The Gemini conversation id (`/app/{id}`)
   */
  async openConversation(frame: Frame, conversationId: string): Promise<void> {
    await frame.goto(this.primaryUrl, { waitUntil: 'domcontentloaded' });
    await this.revealHistorySidebar(frame).catch(() => undefined);

    const anchorSel = `a[href$="/app/${conversationId}"], a[href*="/app/${conversationId}"]`;
    const anchor = await frame
      .waitForSelector(anchorSel, { state: 'attached', timeout: 8000 })
      .catch(() => null);
    if (anchor) {
      await anchor.scrollIntoViewIfNeeded({ timeout: 2000 }).catch(() => undefined);
      await anchor.click({ force: true, timeout: 4000 }).catch(() => undefined);
    } else {
      // Not in the visible Recents window — fall back to a direct load.
      await frame
        .goto(this.conversationUrl(conversationId), { waitUntil: 'domcontentloaded' })
        .catch(() => undefined);
    }
  }

  /**
   * Extract the full loaded Gemini conversation as Markdown.
   *
   * The current Gemini UI renders user turns as `<user-query>` (`.query-text`)
   * and model turns as `<model-response>` (`.markdown-main-panel`) custom
   * elements — the legacy `[data-message-role]` attributes that
   * {@link enumerateMessages} relies on are gone — so the base extractor yields
   * nothing. This walks both turn types in document order.
   *
   * @param frame - The Playwright Frame containing the loaded conversation
   */
  async extractConversationMarkdown(frame: Frame): Promise<string> {
    // Poll for the conversation turns to render. Opening an existing thread in
    // the offscreen automation tab can take a while to fetch + hydrate (large
    // threads keep a <chat-loading-animation> up), so wait up to 60s for a real
    // turn to appear AND the loading spinner to clear, rather than a single
    // fixed check.
    const turnSelector = 'user-query, model-response, .model-response, .query-text';
    const deadline = Date.now() + 60000;
    while (Date.now() < deadline) {
      const state = await frame
        .evaluate(sel => {
          const hasTurn = !!document.querySelector(sel);
          const loading = !!document.querySelector('chat-loading-animation');
          return { hasTurn, loading };
        }, turnSelector)
        .catch(() => ({ hasTurn: false, loading: true }));
      if (state.hasTurn && !state.loading) break;
      await new Promise(r => setTimeout(r, 1000));
    }

    const result = await frame.evaluate(() => {
      const norm = (s: string | null | undefined) =>
        (s || '')
          .replace(/[ \t]+\n/g, '\n')
          .replace(/\n{3,}/g, '\n\n')
          .trim();
      // Walk user + model turns in DOM order. Both custom elements share the
      // conversation container, so a single ordered querySelectorAll preserves
      // the turn sequence.
      const turns = Array.from(
        document.querySelectorAll('user-query, model-response, .model-response'),
      );
      const parts: string[] = [];
      for (const turn of turns) {
        const tag = turn.tagName.toLowerCase();
        if (tag === 'user-query') {
          const q = turn.querySelector('.query-text') || turn;
          const text = norm(q.textContent);
          if (text) parts.push(`## User\n\n${text}`);
        } else {
          const panel =
            turn.querySelector('.markdown-main-panel') ||
            turn.querySelector('[class*="markdown"]') ||
            turn.querySelector('message-content') ||
            turn;
          const text = norm(panel.textContent);
          if (text) parts.push(`## Assistant\n\n${text}`);
        }
      }
      return parts.join('\n\n');
    });

    if (result.trim().length === 0) {
      // Distinguish "still loading" (the offscreen tab never finished fetching
      // the thread — surface an actionable error) from a genuinely empty
      // conversation (return '' so the caller reports it plainly).
      const stillLoading = await frame
        .evaluate(() => !!document.querySelector('chat-loading-animation'))
        .catch(() => false);
      if (stillLoading) {
        throw ChatError.timeout('Gemini conversation history load', 60000);
      }
    }
    return result;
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

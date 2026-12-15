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
 * @see ../docs/Gemini.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
 */

import type { Frame } from 'playwright';
import { extractGeminiDomTurns, normalizeGeminiDomTurns } from '../../chat-history/gemini-dom.js';
import type { NormalizedTurn } from '../../chat-history/markdown.js';
import {
  listGeminiConversationsWithStatus,
  mergeGeminiConversationTimes,
  type GeminiConversationListing,
} from './history-rpc.js';
import {
  classifyGeminiLoginHost,
  classifyGeminiLoginPage,
  isGoogleConsentHost,
} from './login-check.js';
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
  type VerifyLoginOptions,
  type DeepResearchOptions,
  type CapabilityNotice,
} from '../types.js';
import { planGeminiThinking } from './thinking.js';
import { readGeminiDeepResearch, type GeminiDeepResearchSnapshot } from './deep-research-dom.js';
import { describeComposerState } from '../composer-state.js';
import { adapterTrace } from '../trace.js';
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
import { voiceModeControlsFor } from '../../voice/providers.js';
import {
  PageVoiceSession,
  type VoiceModeControls,
  type WebVoiceSessionAdapter,
  type WebVoiceSessionOptions,
} from '../../voice/web-voice-session.js';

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
export class GeminiAdapter
  extends ChatServiceAdapter
  implements GeminiService, WebVoiceSessionAdapter
{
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

  // Gemini has no browser usage source, so `getUsageInfo` is the base
  // adapter's, which fails closed. The authenticated quota fetch this adapter
  // once made (a cookie GET of `/v1internal:retrieveUserQuota` on the page's
  // origin) is not an API Google serves: the RPC is a POST to
  // cloudcode-pa.googleapis.com with the Gemini CLI OAuth token, which the
  // daemon's `google_code_assist.retrieve_user_quota` collector makes
  // (specs/Account-Limits-Dashboard.md, milestone AL12b).

  private readonly attemptedPassiveSsoFrames = new WeakSet<Frame>();

  /**
   * Verify the login status for Gemini.
   *
   * Only `accounts.google.com` is signed out by its URL; another Google host
   * (a consent interstitial) is `unknown`. A Gemini page, or a page on any
   * non-Google host serving it, is read in-page by
   * {@link classifyGeminiLoginPage}: signed out when it shows a sign-in
   * control, signed in only when the account control names the account.
   * Frames that cannot evaluate scripts fall back to the selector lists in
   * `geminiAuthSelectors`. See `specs/Encrypted-Chat-History-Database.md` §6.5.
   *
   * With `options.readOnly` nothing is clicked and no sign-in flow is
   * navigated: Google's consent page (consent.google.com) or inline consent
   * modal is reported as `unknown` with gate `consent_required`, and a
   * signed-out page is `not_authenticated` without the passive SSO attempt
   * (types.ts `VerifyLoginOptions`).
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param options - `readOnly`: click nothing, navigate nowhere
   * @returns Login status indicating authenticated, not_authenticated, or unknown
   */
  async verifyLogin(frame: Frame, options?: VerifyLoginOptions): Promise<LoginStatus> {
    const currentUrl = typeof frame.url === 'function' ? frame.url() : '';
    const onGemini = currentUrl.includes('gemini.google.com');
    const readOnly = options?.readOnly === true;

    if (currentUrl) {
      const host = classifyGeminiLoginHost(currentUrl);
      if (host === 'sign-in-flow') return { status: 'not_authenticated' };
      if (host === 'other-google') {
        return readOnly && isGoogleConsentHost(currentUrl)
          ? { status: 'unknown', gate: 'consent_required' }
          : { status: 'unknown' };
      }
    }

    if (readOnly && onGemini && typeof frame.evaluate === 'function') {
      const consentShown = await frame
        .evaluate(() =>
          Array.from(document.querySelectorAll('button')).some(b => {
            const text = (b.textContent || '').replace(/\s+/g, ' ').trim().toLowerCase();
            return (text === 'accept all' || text === 'i agree') && b.getClientRects().length > 0;
          }),
        )
        .catch(() => false);
      if (consentShown) return { status: 'unknown', gate: 'consent_required' };
    }

    // Dismiss inline Google cookie consent modal ("Before you continue to Google")
    // if rendered directly on gemini.google.com.
    if (!readOnly && onGemini && typeof frame.evaluate === 'function') {
      const dismissedConsent = await frame
        .evaluate(() => {
          const buttons = Array.from(document.querySelectorAll('button'));
          const acceptBtn = buttons.find(b => {
            const text = (b.textContent || '').replace(/\s+/g, ' ').trim().toLowerCase();
            return text === 'accept all' || text === 'i agree';
          });
          if (acceptBtn) {
            acceptBtn.click();
            return true;
          }
          return false;
        })
        .catch(() => false);
      if (dismissedConsent) {
        await new Promise(resolve => setTimeout(resolve, 1500));
      }
    }

    if (typeof frame.evaluate === 'function') {
      const page = await frame.evaluate(classifyGeminiLoginPage).catch(() => undefined);
      if (page) {
        switch (page.state) {
          case 'signed-out':
            return readOnly
              ? { status: 'not_authenticated' }
              : this.signedOutUnlessPassiveSso(frame);
          case 'signed-in':
            return { status: 'authenticated', username: page.account };
          case 'indeterminate':
            return { status: 'unknown' };
        }
      }
    }

    // Selector fallback for frames without script evaluation. Logged-out
    // indicators FIRST: a "Sign in" control is a strong negative signal and
    // avoids false positives from Google infrastructure elements that exist on
    // the page regardless of login state.
    for (const selector of geminiAuthSelectors.loggedOut) {
      try {
        const element = await frame.$(selector);
        if (element) {
          return readOnly ? { status: 'not_authenticated' } : this.signedOutUnlessPassiveSso(frame);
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
   * The verdict for a page that shows a sign-in control.
   *
   * If the profile has active `.google.com` / `accounts.google.com` session
   * cookies (imported from Chrome) but gemini.google.com has not yet minted its
   * subdomain OSID cookie, trigger a one-shot passive SSO handshake through
   * accounts.google.com and check again; otherwise the page is signed out.
   */
  private async signedOutUnlessPassiveSso(frame: Frame): Promise<LoginStatus> {
    if (
      !this.attemptedPassiveSsoFrames.has(frame) &&
      typeof frame.url === 'function' &&
      frame.url().includes('gemini.google.com') &&
      typeof frame.goto === 'function' &&
      typeof frame.page === 'function'
    ) {
      this.attemptedPassiveSsoFrames.add(frame);
      const ssoSucceeded = await this.tryPassiveGoogleSso(frame);
      if (ssoSucceeded) {
        return this.verifyLogin(frame);
      }
    }
    return { status: 'not_authenticated' };
  }

  private async tryPassiveGoogleSso(frame: Frame): Promise<boolean> {
    try {
      const context = frame.page()?.context?.();
      const cookies = context
        ? await context.cookies(['https://www.google.com', 'https://accounts.google.com'])
        : [];
      const hasGoogleAuth = cookies.some(
        c => (c.name === 'SID' || c.name === '__Secure-1PSID') && Boolean(c.value),
      );
      if (!hasGoogleAuth) {
        return false;
      }

      await frame.goto(
        'https://accounts.google.com/ServiceLogin?passive=true&continue=https%3A%2F%2Fgemini.google.com%2Fapp',
        { waitUntil: 'domcontentloaded' },
      );
      await new Promise(resolve => setTimeout(resolve, 2500));

      // If accounts.google.com presents an Account Chooser, click the first
      // signed-in account entry (skipping any row marked "Signed out").
      if (frame.url().includes('accounts.google.com') && typeof frame.evaluate === 'function') {
        const clickedAccount = await frame
          .evaluate(() => {
            const items = Array.from(
              document.querySelectorAll('[data-identifier], [data-email]'),
            ) as HTMLElement[];
            const active = items.find(el => {
              const container =
                el.closest('li, [role="link"], [role="button"], [data-authuser]') ||
                el.parentElement?.parentElement ||
                el;
              const rowText = (container.textContent || el.textContent || '')
                .replace(/\s+/g, ' ')
                .toLowerCase();
              return !rowText.includes('signed out') && !rowText.includes('session expired');
            });
            if (active) {
              active.click();
              return true;
            }
            return false;
          })
          .catch(() => false);
        if (clickedAccount) {
          await new Promise(resolve => setTimeout(resolve, 3000));
        }
      }

      if (frame.url().includes('gemini.google.com')) {
        return true;
      }

      // Navigate back to Gemini so the frame is never left stranded on accounts.google.com
      await frame.goto(this.primaryUrl, { waitUntil: 'domcontentloaded' }).catch(() => undefined);
      await new Promise(resolve => setTimeout(resolve, 1500));
      return false;
    } catch {
      if (typeof frame.url === 'function' && !frame.url().includes('gemini.google.com')) {
        await frame.goto(this.primaryUrl, { waitUntil: 'domcontentloaded' }).catch(() => undefined);
      }
      return false;
    }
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
      // The account control carries the "Google Account: <name>" label on
      // whichever element the current UI uses (an <a> today, a <button> before).
      const accountButton = await frame.$('[aria-label*="Google Account"]');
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
   * Select the Gemini reasoning level before submitting (Gemini persists the
   * last-used one, so it is set on every submit). The mapping of `ah ask`
   * levels onto the picker, for both the legacy flat menu and the Gemini 4
   * picker (models + "Thinking level" submenu, observed 2026-12-02), is
   * {@link planGeminiThinking}.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param level - `ah ask` thinking level (`instant`|`think`|`xthink`|`deep-think`)
   *   or a literal row label
   * @returns a notice when the request was mapped onto something else
   *   (e.g. Deep Think → Deeper analysis + High), otherwise null
   * @throws ChatError 'CapabilityUnavailable' when the required option is
   *   shown as limited ("Limit resets …") or disabled
   */
  async selectThinkingLevel(frame: Frame, level: string): Promise<CapabilityNotice | null> {
    const page = frame.page();
    // Close an open menu, and only an open one: a stray Escape reaching the
    // page after the menu has closed itself is not harmless here.
    const close = async () => {
      for (let i = 0; i < 3; i++) {
        const open = await frame
          .evaluate(() =>
            Array.from(
              document.querySelectorAll('gem-menu[data-visible="true"], [role="menu"]'),
            ).some(el => el.getClientRects().length > 0),
          )
          .catch(() => false);
        if (!open) return;
        await page.keyboard.press('Escape').catch(() => undefined);
        await new Promise(r => setTimeout(r, 300));
      }
    };
    const openMenu = async () => {
      adapterTrace('gemini', 'opening the mode picker');
      // The composer can take a few seconds to render after navigation under
      // load, so wait for the button rather than probing once.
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
        throw ChatError.elementNotFound(
          'Gemini mode picker button',
          geminiModeSelectors.modeButton,
        );
      }
      adapterTrace('gemini', 'clicking the mode picker');
      await modeButton.click({ timeout: GeminiAdapter.MODE_SELECTION_TIMEOUT_MS });
      adapterTrace('gemini', 'mode picker clicked');
      await frame
        .waitForSelector(geminiModeSelectors.menuItemRole, {
          state: 'visible',
          timeout: GeminiAdapter.MODE_SELECTION_TIMEOUT_MS,
        })
        .catch(() => undefined);
    };
    // Visible rows of the open menus, with their state.
    const readRows = () =>
      frame.evaluate((sel: string) => {
        const rows = Array.from(document.querySelectorAll(sel)) as HTMLElement[];
        return rows
          .filter(el => el.getClientRects().length > 0)
          .map(el => ({
            text: (el.textContent || '').replace(/\s+/g, ' ').trim(),
            disabled: el.getAttribute('aria-disabled') === 'true' || el.hasAttribute('disabled'),
          }));
      }, geminiModeSelectors.menuItemRole);
    // Click the visible row whose text starts with `label` (rows carry a
    // trailing descriptor, e.g. "Deeper analysis 4 Neon", "High Extra thorough").
    const clickRow = async (label: string): Promise<'clicked' | 'disabled' | 'missing'> => {
      const deadline = Date.now() + GeminiAdapter.MODE_SELECTION_TIMEOUT_MS;
      while (Date.now() < deadline) {
        const result = await frame.evaluate(
          ({ sel, label }) => {
            const rows = (Array.from(document.querySelectorAll(sel)) as HTMLElement[]).filter(
              el => el.getClientRects().length > 0,
            );
            const norm = (el: Element) => (el.textContent || '').replace(/\s+/g, ' ').trim();
            const row = rows.find(el => norm(el).toLowerCase().startsWith(label.toLowerCase()));
            if (!row) return 'missing';
            if (row.getAttribute('aria-disabled') === 'true' || row.hasAttribute('disabled')) {
              return 'disabled';
            }
            row.dispatchEvent(new MouseEvent('click', { bubbles: true }));
            return 'clicked';
          },
          { sel: geminiModeSelectors.menuItemRole, label },
        );
        if (result !== 'missing') return result;
        await new Promise(r => setTimeout(r, 400));
      }
      return 'missing';
    };
    const unavailable = (requested: string, labels: string[]) =>
      ChatError.capabilityUnavailable({
        capability: level,
        requested,
        reason: labels.some(t => /limit resets/i.test(t)) ? 'quota_exhausted' : 'not_offered',
        message:
          `Gemini "${requested}" is not selectable right now` +
          (labels.some(t => /limit resets/i.test(t))
            ? ' (the mode menu shows "Limit resets …")'
            : ` (menu: ${labels.join(' | ')})`),
      });

    await openMenu();
    const rows = await readRows().catch(() => [] as { text: string; disabled: boolean }[]);
    const plan = planGeminiThinking(
      level,
      rows.map(r => r.text),
    );
    adapterTrace(
      'gemini',
      `thinking level "${level}": rows=${JSON.stringify(rows.map(r => r.text))} plan=${JSON.stringify(
        { ...plan, notice: plan.notice?.reason },
      )}`,
    );

    if (plan.noop) {
      await close();
      return plan.notice ?? null;
    }

    if (plan.legacyRow) {
      const result = await clickRow(plan.legacyRow);
      if (result !== 'clicked') {
        const labels = (await readRows().catch(() => [])).map(r => r.text);
        await close();
        throw unavailable(plan.legacyRow, labels);
      }
      await close();
      return plan.notice ?? null;
    }

    if (plan.model) {
      const result = await clickRow(plan.model);
      if (result !== 'clicked') {
        const labels = (await readRows().catch(() => [])).map(r => r.text);
        await close();
        throw unavailable(plan.model, labels);
      }
      await new Promise(r => setTimeout(r, 600));
      // Selecting a model closes the menu; reopen it for the thinking level.
      const stillOpen = (await readRows().catch(() => [])).some(r =>
        /^thinking level/i.test(r.text),
      );
      if (!stillOpen) await openMenu();
    }

    if (plan.thinking) {
      adapterTrace('gemini', `opening "Thinking level" for "${plan.thinking}"`);
      const opened = await clickRow('Thinking level');
      if (opened !== 'clicked') {
        await close();
        return plan.notice ?? null;
      }
      await new Promise(r => setTimeout(r, 500));
      const result = await clickRow(plan.thinking);
      if (result !== 'clicked') {
        const labels = (await readRows().catch(() => [])).map(r => r.text);
        await close();
        throw unavailable(`Thinking level ${plan.thinking}`, labels);
      }
    }
    await close();
    // Gemini applies a mode change asynchronously: the picker button's label
    // ("Open mode picker, currently Neon High") updates once it has. A prompt
    // sent before that is accepted into the transcript but never answered
    // (observed 2026-12-02), so wait for the label, then let it settle.
    const expected = plan.thinking ? [plan.thinking] : [];
    const deadline = Date.now() + 8000;
    let label = '';
    while (Date.now() < deadline) {
      label =
        (await frame
          .$eval(geminiModeSelectors.modeButton, el => el.getAttribute('aria-label') || '')
          .catch(() => '')) || '';
      if (expected.every(e => label.toLowerCase().includes(e.toLowerCase()))) break;
      await new Promise(r => setTimeout(r, 250));
    }
    // A prompt sent from the page the menu was operated on is accepted into
    // the transcript but never answered (observed 2026-12-02, repeatably,
    // while the same prompt without touching the menu is answered). Gemini
    // keeps the selected mode server-side, so reload and send from a fresh
    // page, on which the selection is already applied.
    const url = page.url();
    await page.goto(url, { waitUntil: 'load', timeout: 45000 }).catch(() => undefined);
    // Wait until the fresh page's picker shows the selection (it renders a
    // few seconds after `load`), so nothing navigates under the typed prompt.
    let applied = '';
    const appliedDeadline = Date.now() + 20000;
    while (Date.now() < appliedDeadline) {
      applied =
        (await frame
          .$eval(geminiModeSelectors.modeButton, el => el.getAttribute('aria-label') || '')
          .catch(() => '')) || '';
      if (applied && expected.every(e => applied.toLowerCase().includes(e.toLowerCase()))) break;
      await new Promise(r => setTimeout(r, 500));
    }
    await frame
      .waitForSelector(geminiSelectors.input.primary, {
        state: 'visible',
        timeout: GeminiAdapter.MODE_SELECTION_TIMEOUT_MS * 2,
      })
      .catch(() => undefined);
    await new Promise(r => setTimeout(r, 2000));
    adapterTrace(
      'gemini',
      `thinking level selected (picker: ${JSON.stringify(label)}; after reload: ${JSON.stringify(applied)})`,
    );
    return plan.notice ?? null;
  }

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
    const uploadFileName = 'review.md';
    try {
      let attached = false;

      // Primary: synthetic drag-drop of a real File onto Gemini's dropzone. The
      // current composer wraps the input in an `xap-uploader-dropzone` whose drop
      // handler reads `dataTransfer.files`, so we build a File in-page and fire
      // dragenter/dragover/drop at the dropzone element itself (the pre-2026-07
      // code targeted the composer form, which the new dropzone ignores). This
      // needs no OS file-chooser dialog.
      await frame
        .evaluate(
          ({ payload, name }) => {
            const dz =
              document.querySelector('xap-uploader-dropzone') ??
              document.querySelector('[class*="uploader-dropzone" i]') ??
              document.querySelector('div.ql-editor[contenteditable="true"]')?.closest('form') ??
              document.querySelector('div.ql-editor[contenteditable="true"]');
            if (!dz) return false;
            const dt = new DataTransfer();
            const file = new File([payload], name, { type: 'text/markdown' });
            dt.items.add(file);
            for (const type of ['dragenter', 'dragover', 'drop']) {
              dz.dispatchEvent(
                new DragEvent(type, { dataTransfer: dt, bubbles: true, cancelable: true }),
              );
            }
            return true;
          },
          { payload: text, name: uploadFileName },
        )
        .catch(() => false);

      // Secondary (if the drop did not take): open "Upload & tools" and drive a
      // real <input type=file> if the menu reveals one, or intercept a filechooser.
      const chipVisible = async () =>
        frame
          .evaluate(fname => {
            const sel =
              '[data-test-id*="file" i], [class*="file-preview" i], [class*="attachment" i], ' +
              'xap-filed-preview, uploader-file-preview, [class*="uploader-file" i], ' +
              'button[aria-label*="Remove" i]';
            if (document.querySelector(sel)) return true;
            // Filename-based fallback: the attachment chip shows the file name.
            return Array.from(document.querySelectorAll('*')).some(
              e =>
                e.children.length === 0 &&
                (e.textContent || '').replace(/\s+/g, ' ').trim() === fname,
            );
          }, uploadFileName)
          .catch(() => false);

      if (!(await chipVisible())) {
        const tools = await frame.$(
          'button[aria-label="Upload & tools"], button[aria-label*="Upload" i], ' +
            'button[aria-label*="add" i]',
        );
        if (tools) {
          const viaChooser = await Promise.all([
            page
              .waitForEvent('filechooser', { timeout: 4000 })
              .then(async c => {
                await c.setFiles(tmpPath);
                return true;
              })
              .catch(() => false),
            (async () => {
              await tools.click().catch(() => undefined);
              await page.waitForTimeout(500);
              // Click an "Upload files" / "Files" menu item if present, which
              // usually reveals or triggers the hidden <input type=file>.
              await frame
                .evaluate(() => {
                  const items = Array.from(
                    document.querySelectorAll('[role="menuitem"], gem-menu-item, button'),
                  ) as HTMLElement[];
                  const it = items.find(e =>
                    /upload files|^files$|upload from|computer/i.test(
                      (e.textContent || '').replace(/\s+/g, ' ').trim(),
                    ),
                  );
                  it?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
                })
                .catch(() => undefined);
              await page.waitForTimeout(400);
              const fileInput = await frame.$('input[type="file"]');
              if (fileInput) await fileInput.setInputFiles(tmpPath).catch(() => undefined);
            })(),
          ]);
          if (viaChooser[0] === true) attached = true;
          await page.keyboard.press('Escape').catch(() => undefined);
        }
      }

      // Wait for the attachment chip / filename to appear (upload processing).
      const attachDeadline = Date.now() + 60000;
      while (Date.now() < attachDeadline) {
        if (attached || (await chipVisible())) {
          attached = true;
          break;
        }
        await page.waitForTimeout(500);
      }
      if (!attached) {
        const postDrop = await frame
          .evaluate(fname => {
            const fileish = Array.from(
              document.querySelectorAll(
                '[class*="file" i], [class*="attach" i], [class*="upload" i], [class*="preview" i]',
              ),
            )
              .slice(0, 25)
              .map(e => ({
                tag: e.tagName.toLowerCase(),
                cls: (e.getAttribute('class') || '').slice(0, 50),
                text: (e.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 40),
              }));
            return {
              hasFileInput: !!document.querySelector('input[type="file"]'),
              filenameVisible: Array.from(document.querySelectorAll('*')).some(
                e =>
                  e.children.length === 0 &&
                  (e.textContent || '').replace(/\s+/g, ' ').trim() === fname,
              ),
              fileish,
            };
          }, uploadFileName)
          .catch(e => ({ error: String(e) }));
        throw new ChatError(
          'ElementNotFound',
          `Gemini upload attachment chip not found after drop onto the dropzone. ` +
            `Post-drop DOM: ${JSON.stringify(postDrop)}`,
          { selector: 'attachment chip / filename' },
        );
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
    const notices: CapabilityNotice[] = [];
    adapterTrace(
      'gemini',
      `submitPrompt mode=${options?.mode ?? '-'} deepResearch=${options?.deepResearch === true}`,
    );
    if (options?.mode) {
      const notice = await this.selectThinkingLevel(frame, options.mode);
      if (notice) notices.push(notice);
    }
    const countUserTurns = () =>
      frame
        .evaluate(() => document.querySelectorAll('user-query, .user-query').length)
        .catch(() => 0);
    const baselineUserTurns = await countUserTurns();

    await this.clearComposer(frame);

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

    adapterTrace('gemini', 'prompt typed; submitting');
    // Step 2: Click the send button, fall back to pressing Enter.
    try {
      await this.clickSubmit(frame);
    } catch {
      await frame.page().keyboard.press('Enter');
    }
    adapterTrace('gemini', 'submitted; polling for the reply');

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

    let researchStarted = false;
    let lastTraceAt = 0;
    let submitLanded = false;
    const submitDeadline = Date.now() + 60000;
    while (Date.now() - startTime < timeout) {
      // The prompt must land (a new user turn) within a minute, whatever the
      // mode, or a patient wait becomes a silent hang until the timeout.
      if (!submitLanded) {
        submitLanded = (await countUserTurns()) > baselineUserTurns;
        if (!submitLanded && Date.now() > submitDeadline) {
          throw ChatError.streamingError(
            `Gemini did not accept the prompt within 60s (no new turn). Page state: ${await describeComposerState(frame)}`,
          );
        }
      }
      // Deep research first answers with a research plan and waits for the
      // user to press "Start research"; until then nothing runs. Press it once
      // (the plan text is not the answer, so the poll resets after it).
      if (options?.deepResearch === true && !researchStarted) {
        researchStarted = await frame
          .evaluate(() => {
            const buttons = Array.from(document.querySelectorAll('button')) as HTMLElement[];
            const start = buttons.find(
              b =>
                b.getClientRects().length > 0 &&
                /^start research$/i.test((b.innerText || b.textContent || '').trim()),
            );
            if (!start) return false;
            start.click();
            return true;
          })
          .catch(() => false);
        if (researchStarted) {
          lastContent = '';
          responseAppeared = false;
          lastChangeTime = Date.now();
          await new Promise(r => setTimeout(r, 2000));
          continue;
        }
      }
      const content = await this.extractLastResponseContent(frame);
      if (Date.now() - lastTraceAt > 10000) {
        lastTraceAt = Date.now();
        // Counts and timings only: never page text in a trace.
        const dom = await frame
          .evaluate(() => {
            const turns = document.querySelectorAll('model-response, .model-response');
            const last = turns[turns.length - 1] as HTMLElement | undefined;
            const net = (performance.getEntriesByType('resource') as PerformanceResourceTiming[])
              .filter(e => /StreamGenerate|batchexecute/.test(e.name))
              .slice(-3)
              .map(
                e =>
                  `${e.name.split('?')[0].split('/').pop()}:${Math.round(e.startTime)}+${Math.round(e.duration)}ms`,
              );
            const dialogs = Array.from(
              document.querySelectorAll(
                '[role="dialog"], [role="alertdialog"], mat-dialog-container',
              ),
            ).filter(e => e.getClientRects().length > 0).length;
            return (
              `turns=${turns.length} uq=${document.querySelectorAll('user-query').length} ` +
              `lastChars=${(last?.innerText || '').trim().length} url=${location.pathname} ` +
              `net=${JSON.stringify(net)} dialogs=${dialogs}`
            );
          })
          .catch(e => String(e));
        adapterTrace(
          'gemini',
          `poll: chars=${content.length} appeared=${responseAppeared} landed=${submitLanded} ` +
            `sinceChange=${Date.now() - lastChangeTime}ms ${dom}`,
        );
      }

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
        // No response appeared within the grace period. That is an error, not
        // an empty answer (an empty `completed` printed as a blank reply).
        throw ChatError.streamingError(
          `Gemini started no reply within ${Math.round(maxWaitForResponseMs / 1000)}s of accepting the prompt. ` +
            `Page state: ${await describeComposerState(frame)}`,
          true,
        );
      }

      // Every mode, Deep Think and Deep research included, opens a reply turn
      // (`<model-response>`, with a plan or a "thinking" header) within
      // seconds. None after two minutes means the prompt was accepted into
      // the transcript but never answered (observed 2026-12-02 after the mode
      // picker was used): fail then instead of waiting out a patient timeout.
      if (submitLanded && !responseAppeared && Date.now() - startTime > 120000) {
        const turns = await frame
          .evaluate(() => document.querySelectorAll('model-response, .model-response').length)
          .catch(() => 0);
        if (turns === 0) {
          throw ChatError.streamingError(
            `Gemini accepted the prompt but opened no reply turn within 120s. Page state: ${await describeComposerState(frame)}`,
            true,
          );
        }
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

    // Step 5: Yield 'completed' with the last full snapshot as the authoritative
    // response. Polling yields `text_delta` events for live display, but a slow
    // response (especially Deep Think) re-renders such that a later snapshot is
    // NOT a prefix of the earlier one — e.g. markdown tables reflow and citation
    // chips get inserted — so accumulating the deltas duplicates the whole answer.
    // The consumer prefers `content` over the accumulated deltas (matches the
    // ChatGPT adapter). Without this, `--no-stream` reviews came out 2-3× repeated.
    yield {
      event: 'completed',
      durationMs,
      content: lastContent,
      ...(notices.length > 0 ? { notices } : {}),
    } as ChatStreamEvent;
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
    // Scrape the sidebar's `/app/{id}` anchors via the shared base helper (which
    // extracts ids through `conversationIdFromUrl` and applies dedup + limit).
    return this.listChatsFromSidebar(frame, options);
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
    // Wait for the Gemini SPA shell (composer or side-nav) to mount first;
    // verifyLogin can succeed on the top Google Account bar before Angular
    // finishes bootstrapping the chat shell.
    await frame
      .waitForSelector(
        'div.ql-editor, bard-sidenav, side-navigation-v2, side-navigation-content, mat-sidenav, .sidenav-with-history-container, button[aria-label*="Main menu" i], button[aria-label*="Open sidebar" i]',
        { state: 'attached', timeout: 15000 },
      )
      .catch(() => undefined);

    // "Open" for scraping purposes means the sidebar is not collapsed and actual
    // recent-conversation rows are in the DOM.
    const isOpen = () =>
      frame
        .evaluate(() => {
          const collapsed = !!document.querySelector(
            '.sidenav-with-history-container.collapsed, bard-sidenav.collapsed',
          );
          if (collapsed) return false;
          return !!document.querySelector(
            'a[href*="/app/c_"], [data-test-id="conversation"], div.conversation, .conversation-items-container [role="listitem"]',
          );
        })
        .catch(() => false);

    if (await isOpen()) {
      return;
    }

    // Gemini's left rail is collapsed by default and renders the recent
    // conversation list only after (a) the rail is expanded via the "Open
    // sidebar" / "Main menu" control and (b) the "Recents" section is toggled
    // open. The exact aria-labels have drifted across revisions, so match by
    // keyword. Both clicks are retried (a click can land before Angular wires
    // the handler).
    const clickButtonMatching = async (keywords: string[]): Promise<boolean> => {
      const handles = await frame
        .$$('button[aria-label], [role="button"][aria-label], button[mattooltip], [data-test-id]')
        .catch(() => []);
      for (const h of handles) {
        const label = (
          (await h.getAttribute('aria-label').catch(() => '')) ||
          (await h.getAttribute('mattooltip').catch(() => '')) ||
          (await h.getAttribute('data-test-id').catch(() => '')) ||
          ''
        )
          .trim()
          .toLowerCase();
        if (keywords.some(k => label.includes(k))) {
          await h.scrollIntoViewIfNeeded({ timeout: 2000 }).catch(() => undefined);
          await h.click({ force: true, timeout: 3000 }).catch(() => undefined);
          return true;
        }
      }
      return false;
    };

    for (let attempt = 0; attempt < 4; attempt++) {
      // Expand the rail if still collapsed or if no conversation container is visible yet.
      const shouldClickMenu = await frame
        .evaluate(() => {
          const collapsedContainer = document.querySelector(
            '.sidenav-with-history-container.collapsed, bard-sidenav.collapsed, mat-sidenav:not([opened])',
          );
          if (collapsedContainer) return true;
          const anyConvContainer = document.querySelector(
            '.conversation-items-container, .conversations-container, [data-test-id="conversation"], div.conversation',
          );
          return !anyConvContainer;
        })
        .catch(() => true);
      if (shouldClickMenu) {
        await clickButtonMatching(['open sidebar', 'expand', 'main menu', 'side-nav-menu-button']);
        await new Promise(r => setTimeout(r, 900));
      }

      // Ensure the "Recents" section is expanded so its conversations render.
      const hasConversations = await isOpen();
      if (!hasConversations) {
        await clickButtonMatching(['toggle recents', 'recents', 'show more', 'recent']);
        await frame
          .waitForSelector('[data-test-id="conversation"], div.conversation, a[href*="/app/"]', {
            state: 'attached',
            timeout: 5000,
          })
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
   * items directly. It returns `[]` only when the sidebar is empty and the
   * `MaZiqc` listing RPC answered with no rows; when neither yields anything
   * it raises a diagnostic error listing candidate sidebar elements rather
   * than silently returning `[]`.
   *
   * @param frame - The Playwright Frame containing the Gemini UI
   * @param options - Optional listing options (`limit`)
   */
  async listThreads(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    return (await this.listThreadsWithListing(frame, options)).threads;
  }

  /**
   * {@link listThreads}, also returning the `MaZiqc` listing's own status, so
   * the chat-history sync can tell a listing followed to its end from a
   * sidebar-only or cut one (`specs/Chat-History-Sync-State.md` §5.4).
   */
  async listThreadsWithListing(
    frame: Frame,
    options?: ListChatsOptions,
  ): Promise<{ threads: ChatSummary[]; listing: GeminiConversationListing }> {
    await this.revealHistorySidebar(frame).catch(() => undefined);

    const targetLimit = options?.limit && options.limit > 0 ? options.limit : 2000;

    // Scroll the Recents container and click "Show more" / "More" buttons to
    // pull in all paginated/virtualized conversation rows.
    await frame
      .evaluate(async (maxItems: number) => {
        const countRows = () =>
          document.querySelectorAll(
            'a[href*="/app/"], [data-test-id="conversation"], div.conversation',
          ).length;

        let lastCount = countRows();
        let stagnantRounds = 0;

        for (let i = 0; i < 40; i++) {
          if (lastCount >= maxItems) break;

          // Click "Show more" / "More" button inside the side navigation if present
          const buttons = Array.from(
            document.querySelectorAll(
              'side-navigation-content button, mat-sidenav button, .conversations-container button, [ data-test-id="show-more" ], button[aria-label*="more" i]',
            ),
          ) as HTMLElement[];
          for (const btn of buttons) {
            const txt = (btn.textContent || btn.getAttribute('aria-label') || '')
              .replace(/\s+/g, ' ')
              .trim()
              .toLowerCase();
            if (txt === 'show more' || txt === 'more' || txt.includes('show more')) {
              btn.click();
            }
          }

          // Scroll all scrollable containers in the side panel
          const scrollers = Array.from(
            document.querySelectorAll(
              'infinite-scroller, .conversations-container, .conversation-items-container, side-navigation-content, mat-sidenav, .sidenav-with-history-container',
            ),
          ) as HTMLElement[];
          for (const s of scrollers) {
            if (s.scrollHeight > s.clientHeight) {
              s.scrollTop = s.scrollHeight;
            }
          }
          const rows = document.querySelectorAll(
            '[data-test-id="conversation"], div.conversation, a[href*="/app/"]',
          );
          if (rows.length > 0) {
            rows[rows.length - 1].scrollIntoView({ block: 'end' });
          }

          await new Promise(r => setTimeout(r, 350));
          const nowCount = countRows();
          if (nowCount <= lastCount) {
            stagnantRounds++;
            if (stagnantRounds >= 4) break;
          } else {
            lastCount = nowCount;
            stagnantRounds = 0;
          }
        }
      }, targetLimit)
      .catch(() => undefined);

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
        const bareId = id.replace(/^c_/, '');
        out.push({
          id,
          title: titleFromElement(row) || undefined,
          url: `https://gemini.google.com/app/${bareId}`,
        });
      }
      return out;
    });

    // The sidebar shows no dates; the web app's own listing RPC has each
    // conversation's last-activity time (see ./history-rpc.ts).
    const rpc: GeminiConversationListing = await listGeminiConversationsWithStatus(
      frame,
      targetLimit,
    ).catch(() => ({
      answered: false,
      items: [],
      complete: false,
    }));
    const rpcListed = rpc.items;

    if (scraped.length === 0 && rpcListed.length > 0) {
      return { threads: mergeGeminiConversationTimes([], rpcListed, options?.limit), listing: rpc };
    }

    // The listing RPC answered "no conversations". That is an empty account
    // only on a signed-in page: Gemini serves signed-out visitors the same
    // empty sidebar, so callers that act on an empty list (the backfill)
    // re-check the login before reporting it (chat-history/backfill.ts).
    if (scraped.length === 0 && rpc.answered) {
      return { threads: [], listing: rpc };
    }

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
          const buttons = Array.from(
            document.querySelectorAll('button, [role="button"], [data-test-id]'),
          )
            .slice(0, 30)
            .map(el => ({
              tag: el.tagName.toLowerCase(),
              aria: el.getAttribute('aria-label') || undefined,
              testId: el.getAttribute('data-test-id') || undefined,
              text: (el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 40) || undefined,
            }));
          const bodySnippet = (document.body?.innerText || '')
            .replace(/\s+/g, ' ')
            .trim()
            .slice(0, 300);
          return {
            url: location.href,
            title: document.title,
            collapsed,
            appHrefs,
            convCounts,
            buttons,
            bodySnippet,
          };
        })
        .catch(() => ({
          url: '',
          title: '',
          collapsed: null,
          appHrefs: [],
          convCounts: {},
          buttons: [],
          bodySnippet: '',
        }));
      throw ChatError.elementNotFound(
        'Gemini conversation list',
        `No conversation rows found in the side panel (url=${diag.url}, title=${diag.title}, ` +
          `collapsed=${diag.collapsed}, counts=${JSON.stringify(diag.convCounts)}, ` +
          `hrefs=${JSON.stringify(diag.appHrefs)}, buttons=${JSON.stringify(diag.buttons)}, ` +
          `body=${JSON.stringify(diag.bodySnippet)}). The Recents sidebar may not have expanded.`,
      );
    }

    return {
      threads: mergeGeminiConversationTimes(
        this.finalizeThreadSummaries(scraped, options),
        rpcListed,
        options?.limit,
      ),
      listing: rpc,
    };
  }

  /**
   * Open an existing Gemini conversation via the SPA rather than a cold
   * direct-URL load.
   *
   * Navigating straight to `/app/{id}` in a freshly-opened automation tab races
   * Gemini's app bootstrap: the history fetch loses the race and the UI settles
   * on its empty "zero-state" (a new-chat landing) instead of the thread. So we
   * open the app home, reveal the Recents sidebar (which lists threads as
   * `<a href="/app/{id}">` anchors or `[data-test-id="conversation"]` rows), and
   * click the matching row — the Angular router then loads the conversation the
   * same way a human click does. Falls back to a direct navigation if the thread
   * isn't in the sidebar.
   *
   * @param frame - The Playwright Frame to navigate
   * @param conversationId - The Gemini conversation id (`/app/{id}` or `c_{id}`)
   */
  async openConversation(frame: Frame, conversationId: string): Promise<void> {
    const bareId = conversationId.replace(/^c_/, '');
    const cId = `c_${bareId}`;

    if (!frame.url().includes('gemini.google.com/app')) {
      await frame.goto(this.primaryUrl, { waitUntil: 'domcontentloaded' });
    }
    await this.revealHistorySidebar(frame).catch(() => undefined);

    const prevSig = await frame
      .evaluate(() => {
        const firstTurn = document.querySelector('user-query, model-response');
        return `${location.href}::${(firstTurn?.textContent || '').trim().slice(0, 80)}`;
      })
      .catch(() => '');

    const clickedInSidebar = await frame
      .evaluate(
        async ({ bare, prefixed }) => {
          const findRow = (): HTMLElement | null => {
            const candidates = Array.from(
              document.querySelectorAll(
                'a[href*="/app/"], [data-test-id="conversation"], div.conversation, [role="listitem"] .conversation-title, .conversation-items-container',
              ),
            ) as HTMLElement[];
            for (const el of candidates) {
              for (let node: HTMLElement | null = el; node; node = node.parentElement) {
                for (const attr of Array.from(node.attributes)) {
                  if (attr.value.includes(prefixed) || attr.value.includes(`/app/${bare}`)) {
                    const clickable =
                      (el.matches(
                        '[data-test-id="conversation"], div.conversation, a[href*="/app/"]',
                      )
                        ? el
                        : (el.querySelector(
                            '[data-test-id="conversation"], div.conversation, a[href*="/app/"]',
                          ) as HTMLElement | null)) || el;
                    return clickable;
                  }
                }
                if (node.tagName === 'SIDE-NAVIGATION-CONTENT' || node.tagName === 'MAT-SIDENAV') {
                  break;
                }
              }
            }
            return null;
          };

          const getScrollers = (): HTMLElement[] =>
            Array.from(
              document.querySelectorAll(
                'infinite-scroller, .conversations-container, .conversation-items-container, side-navigation-content, mat-sidenav, .sidenav-with-history-container',
              ),
            ) as HTMLElement[];

          let target = findRow();
          if (!target) {
            for (const s of getScrollers()) {
              s.scrollTop = 0;
            }
            await new Promise(r => setTimeout(r, 200));
            target = findRow();
          }

          if (!target) {
            for (let step = 0; step < 15 && !target; step++) {
              const moreBtn = Array.from(
                document.querySelectorAll(
                  'side-navigation-content button, mat-sidenav button, .conversations-container button, [data-test-id*="show-more"], [data-test-id*="load-more"]',
                ),
              ).find(b =>
                /show more|load more|more chats|more conversations/i.test(
                  (b.textContent || '') + ' ' + (b.getAttribute('aria-label') || ''),
                ),
              ) as HTMLElement | undefined;
              if (moreBtn) {
                moreBtn.click();
              }
              for (const s of getScrollers()) {
                if (s.scrollHeight > s.clientHeight) {
                  s.scrollTop = Math.min(
                    s.scrollHeight,
                    s.scrollTop + Math.max(300, Math.floor(s.clientHeight * 0.85)),
                  );
                }
              }
              const rows = document.querySelectorAll(
                '[data-test-id="conversation"], div.conversation, a[href*="/app/"]',
              );
              if (rows.length > 0) {
                rows[rows.length - 1].scrollIntoView({ block: 'end' });
              }
              await new Promise(r => setTimeout(r, 250));
              target = findRow();
            }
          }

          if (target) {
            target.scrollIntoView({ block: 'center' });
            target.click();
            return true;
          }
          return false;
        },
        { bare: bareId, prefixed: cId },
      )
      .catch(() => false);

    if (clickedInSidebar) {
      const switchDeadline = Date.now() + 6000;
      while (Date.now() < switchDeadline) {
        await new Promise(r => setTimeout(r, 200));
        const transitioned = await frame
          .evaluate(
            ({ bare, prev }) => {
              const firstTurn = document.querySelector('user-query, model-response');
              const curText = (firstTurn?.textContent || '').trim();
              const curSig = `${location.href}::${curText.slice(0, 80)}`;
              return (location.href.includes(bare) || curSig !== prev) && curText.length > 0;
            },
            { bare: bareId, prev: prevSig },
          )
          .catch(() => false);
        if (transitioned) break;
      }
    } else if (!frame.url().includes('gemini.google.com/app')) {
      // Only fall back to a full navigation if we are not already inside the Gemini SPA.
      await frame
        .goto(this.conversationUrl(bareId), { waitUntil: 'domcontentloaded' })
        .catch(() => undefined);
    }
  }

  /**
   * Extract the loaded conversation's turns as Markdown with their citations.
   *
   * Used by chat-history backfill when the `hNvQHb` read RPC is unavailable;
   * {@link extractConversationMarkdown} formats the same turns as one
   * document. Waits (briefly) for the opened conversation to render.
   *
   * @param frame - The Playwright Frame containing the loaded conversation
   */
  async extractConversationTurns(frame: Frame): Promise<NormalizedTurn[]> {
    await this.waitForConversationRender(frame);
    return normalizeGeminiDomTurns(await frame.evaluate(extractGeminiDomTurns));
  }

  /** Poll until the opened conversation shows turns and no visible spinner (max ~4.5 s). */
  private async waitForConversationRender(frame: Frame): Promise<void> {
    // Poll for the conversation turns to render. Note that Gemini keeps a
    // hidden `<chat-loading-animation>` element attached inside each
    // `<model-response>`, so check visibility + rendered text rather than mere
    // DOM presence of `chat-loading-animation`.
    const turnSelector = 'user-query, model-response, .model-response, .query-text';
    const deadline = Date.now() + 4500;
    while (Date.now() < deadline) {
      const state = await frame
        .evaluate(sel => {
          const turnEls = Array.from(document.querySelectorAll(sel));
          const hasTurn = turnEls.some(el => (el.textContent || '').trim().length > 0);
          const spinners = Array.from(
            document.querySelectorAll('chat-loading-animation'),
          ) as HTMLElement[];
          const visibleLoading = spinners.some(el => {
            if (!el.offsetParent) return false;
            const style = window.getComputedStyle(el);
            return (
              style.display !== 'none' &&
              style.visibility !== 'hidden' &&
              parseFloat(style.opacity || '1') > 0
            );
          });
          return { hasTurn, loading: visibleLoading };
        }, turnSelector)
        .catch(() => ({ hasTurn: false, loading: true }));
      if (state.hasTurn && !state.loading) break;
      await new Promise(r => setTimeout(r, 250));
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
    // Convert the rendered turns back to Markdown (paragraphs, lists,
    // headings, tables and fenced code survive; see `gemini-dom.ts`). The
    // role headings are applied by the shared `formatConversationTurns`.
    const turns = await this.extractConversationTurns(frame);

    const result = this.formatConversationTurns(turns);

    if (result.trim().length === 0) {
      const stillLoading = await frame
        .evaluate(() => {
          const spinners = Array.from(
            document.querySelectorAll('chat-loading-animation'),
          ) as HTMLElement[];
          return spinners.some(el => {
            if (!el.offsetParent) return false;
            const style = window.getComputedStyle(el);
            return style.display !== 'none' && style.visibility !== 'hidden';
          });
        })
        .catch(() => false);
      if (stillLoading) {
        throw ChatError.timeout('Gemini conversation history load', 12000);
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

    // Strategy 0 (observed 2026-12-02): the composer's "Upload & tools"
    // button opens a menu whose "More tools" row opens a submenu of
    // `menuitemcheckbox` rows: Canvas, "Deep research", Guided learning.
    toggled = await this.enableDeepResearchViaMoreTools(frame);
    // On the current UI ("Upload & tools" present) the legacy strategies
    // below would match "Upload & tools" as a "Tools" button and could click
    // an unrelated "Deep research" text, so only this path is retried there.
    const currentUi = await frame
      .$('button[aria-label="Upload & tools"]')
      .then(el => el !== null)
      .catch(() => false);
    if (!toggled && currentUi) {
      await page.waitForTimeout(1500);
      toggled = await this.enableDeepResearchViaMoreTools(frame);
      if (!toggled) {
        throw ChatError.capabilityUnavailable({
          capability: 'deep-research',
          requested: 'Deep research',
          reason: 'not_offered',
          message:
            'Gemini offers no Deep research under "Upload & tools" › "More tools" on this account right now',
        });
      }
    }

    // Strategy 1: Click "Tools" button then "Deep Research" menu item
    const toolsSelectors = [
      'button:has-text("Tools")',
      'button[aria-label="Tools"]',
      '[role="button"]:has-text("Tools")',
    ];

    for (const toolsSel of toggled ? [] : toolsSelectors) {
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
      throw ChatError.capabilityUnavailable({
        capability: 'deep-research',
        requested: 'Deep research',
        reason: 'not_offered',
        message:
          'Gemini offers no Deep research option on this account (tried Upload & tools → ' +
          `More tools, Tools, and direct toggles; elements: ${JSON.stringify(diagElements)})`,
      });
    }

    // Gemini says a run "might take up to 60 minutes"; observed runs took
    // about ten. The caller's timeout bounds it; the default is generous.
    const timeout = options?.maxDurationMs ?? 60 * 60 * 1000;
    yield* this.runDeepResearch(frame, query, timeout);
  }

  /** How often a Deep research run is polled. */
  private static readonly DEEP_RESEARCH_POLL_MS = 5000;

  /** A Deep research page unchanged for this long is reloaded. */
  private static readonly DEEP_RESEARCH_STALL_MS = 5 * 60 * 1000;

  /**
   * Submit a Deep research query (Deep research already selected) and wait
   * through the plan, the research phase, and the report: press "Start
   * research" on the proposed plan, follow the status line, and return the
   * report from `deep-research-immersive-panel` once the run is done, never
   * the plan or the progress text (see `deep-research-dom.ts`).
   */
  private async *runDeepResearch(
    frame: Frame,
    query: string,
    timeout: number,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    const startTime = Date.now();
    const page = frame.page();
    const read = (): Promise<GeminiDeepResearchSnapshot> =>
      frame.evaluate(readGeminiDeepResearch).catch(() => ({
        phase: 'none' as const,
        startButton: false,
        stopButton: false,
        status: null,
        panelOpen: false,
        entryChip: false,
        title: null,
        report: '',
        refusal: null,
      }));

    await this.clearComposer(frame);
    await this.typeIntoInput(frame, query);
    try {
      await this.clickSubmit(frame);
    } catch {
      await page.keyboard.press('Enter');
    }
    yield { event: 'started', timestamp: new Date() } as ChatStreamEvent;
    adapterTrace('gemini', 'deep research submitted');

    let started = false;
    let lastStatus: string | null = null;
    let lastReport = '';
    let reportStableSince = 0;
    let lastProgressAt = Date.now();
    let lastSignature = '';
    let lastSnapTrace = 0;
    while (Date.now() - startTime < timeout) {
      const snap = await read();
      if (Date.now() - lastSnapTrace > 30000) {
        lastSnapTrace = Date.now();
        adapterTrace(
          'gemini',
          `deep research poll: phase=${snap.phase} start=${snap.startButton} stop=${snap.stopButton} panel=${snap.panelOpen} chip=${snap.entryChip} reportChars=${snap.report.length}`,
        );
      }

      // The run continues on Google's side once started; a page that shows no
      // change for a long time (the status stuck on "Starting research…",
      // observed 2026-12-03) is refreshed from the conversation URL.
      const signature = `${snap.phase}|${snap.status}|${snap.report.length}|${snap.stopButton}`;
      if (signature !== lastSignature) {
        lastSignature = signature;
        lastProgressAt = Date.now();
      } else if (
        started &&
        snap.phase !== 'done' &&
        Date.now() - lastProgressAt > GeminiAdapter.DEEP_RESEARCH_STALL_MS
      ) {
        adapterTrace(
          'gemini',
          `deep research: no change for ${GeminiAdapter.DEEP_RESEARCH_STALL_MS / 60000} min; reloading`,
        );
        await page.reload({ waitUntil: 'load', timeout: 60000 }).catch(() => undefined);
        await new Promise(r => setTimeout(r, 5000));
        lastProgressAt = Date.now();
        continue;
      }

      if (snap.phase === 'plan' && snap.startButton && !started) {
        const clicked = await frame
          .locator('button', { hasText: /^\s*Start research\s*$/i })
          .last()
          .click({ timeout: 10000 })
          .then(() => true)
          .catch(() => false);
        if (clicked) {
          started = true;
          adapterTrace('gemini', 'pressed "Start research"');
          yield {
            event: 'research_plan_created',
            steps: [{ index: 0, description: 'Gemini Deep research', query }],
            estimatedDurationMs: timeout,
          } as ChatStreamEvent;
        }
      }
      if (snap.phase === 'running') started = true;

      if (snap.status && snap.status !== lastStatus) {
        lastStatus = snap.status;
        adapterTrace('gemini', `deep research: ${snap.status}`);
        yield {
          event: 'research_step_update',
          stepIndex: 0,
          status: 'in_progress',
          detail: snap.status,
        } as ChatStreamEvent;
      }

      if (snap.phase === 'done') {
        if (!snap.panelOpen && snap.entryChip) {
          await frame
            .locator('model-response immersive-entry-chip')
            .last()
            .click({ timeout: 10000 })
            .catch(() => undefined);
        } else if (snap.report) {
          // The report renders in pieces; return it once it holds still.
          if (snap.report !== lastReport) {
            lastReport = snap.report;
            reportStableSince = Date.now();
          } else if (Date.now() - reportStableSince > 5000) {
            const title = snap.title?.trim();
            const content =
              title && !snap.report.startsWith(title)
                ? `# ${title}\n\n${snap.report}`
                : snap.report;
            adapterTrace('gemini', `deep research done: ${content.length} chars`);
            yield { event: 'text_delta', content } as ChatStreamEvent;
            yield {
              event: 'completed',
              durationMs: Date.now() - startTime,
              content,
            } as ChatStreamEvent;
            return;
          }
        }
      }

      // Gemini declined the run (capacity): a typed, retryable outcome.
      if (snap.refusal && !started) {
        throw ChatError.capabilityUnavailable({
          capability: 'deep-research',
          requested: 'Deep research',
          reason: 'quota_exhausted',
          message: `Gemini declined the Deep research run: "${snap.refusal}"`,
        });
      }

      // No plan, run or report three minutes after the submit: the query did
      // not start a Deep research run.
      if (snap.phase === 'none' && !started && Date.now() - startTime > 180000) {
        throw ChatError.streamingError(
          `Gemini started no Deep research run within 180s of the submit. Page state: ${await describeComposerState(frame)}`,
          true,
        );
      }

      await new Promise(r => setTimeout(r, GeminiAdapter.DEEP_RESEARCH_POLL_MS));
    }
    throw ChatError.timeout(`Gemini Deep research (last status: ${lastStatus ?? 'none'})`, timeout);
  }

  /**
   * Empty the composer. Gemini keeps an unsent draft across sessions, and
   * typing appends to it (observed 2026-12-02: a draft holding the previous
   * runs' prompt three times over).
   */
  private async clearComposer(frame: Frame): Promise<void> {
    await frame
      .evaluate(sel => {
        const editor = document.querySelector(sel) as HTMLElement | null;
        if (!editor || !(editor.innerText || '').trim()) return;
        editor.focus();
        document.execCommand('selectAll');
        document.execCommand('delete');
      }, geminiSelectors.input.primary)
      .catch(() => undefined);
  }

  /**
   * Turn on Deep research through "Upload & tools" → "More tools" →
   * `menuitemcheckbox` "Deep research" (2026-12-02 UI). Leaves it on when it
   * already is.
   *
   * @returns true when Deep research is now on
   */
  private async enableDeepResearchViaMoreTools(frame: Frame): Promise<boolean> {
    const page = frame.page();
    // Already on: the composer shows a "Deselect Deep research" chip.
    const isOn = () =>
      frame
        .evaluate(() =>
          Array.from(document.querySelectorAll('button')).some(
            b =>
              b.getClientRects().length > 0 &&
              /^deselect deep research$/i.test(b.getAttribute('aria-label') || ''),
          ),
        )
        .catch(() => false);
    if (await isOn()) {
      adapterTrace('gemini', 'deep research already selected');
      return true;
    }
    // DOM clicks, as a person's would land: Playwright's actionability checks
    // stall on these Angular CDK menus (observed 2026-12-03), while the
    // elements' own click handlers open them at once.
    const step = (script: string) => frame.evaluate(script).catch(() => 'error') as Promise<string>;
    await frame
      .waitForSelector('button[aria-label="Upload & tools"]', { state: 'visible', timeout: 20000 })
      .catch(() => undefined);
    const opened = await step(
      `(() => { const b = document.querySelector('button[aria-label="Upload & tools"]'); if (!b) return 'missing'; b.click(); return 'ok'; })()`,
    );
    if (opened !== 'ok') return false;
    await page.waitForTimeout(1200);
    const more = await step(
      `(() => { const m = Array.from(document.querySelectorAll('[role="menuitem"]')).find(e => /^\\s*More tools/.test(e.textContent || '')); if (!m) return 'missing'; m.click(); return 'ok'; })()`,
    );
    if (more !== 'ok') {
      await page.keyboard.press('Escape').catch(() => undefined);
      return false;
    }
    await page.waitForTimeout(1200);
    const toggled = await step(
      `(() => { const m = Array.from(document.querySelectorAll('[role="menuitemcheckbox"]')).find(e => /deep research/i.test(e.textContent || '')); if (!m) return 'missing'; if (m.getAttribute('aria-checked') !== 'true') m.click(); return 'ok'; })()`,
    );
    await page.waitForTimeout(1500);
    const on = toggled === 'ok' && (await isOn());
    adapterTrace(
      'gemini',
      `deep research selection: menu=${opened} more=${more} toggle=${toggled} on=${on}`,
    );
    if (!on) {
      await page.keyboard.press('Escape').catch(() => undefined);
      await page.keyboard.press('Escape').catch(() => undefined);
    }
    return on;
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

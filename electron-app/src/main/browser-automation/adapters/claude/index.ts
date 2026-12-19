/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Claude.ai adapter for browser automation.
 * Implements the ChatServiceAdapter interface for the Claude web interface.
 *
 * Supported features:
 * - Login verification
 * - Model selection (Opus, Sonnet, Haiku)
 * - Web search toggle
 * - File upload
 * - Chat history management
 * - Chat export and sharing
 * - Extended thinking (Pro/Max)
 * - Artifacts (code, documents, React, SVG, Mermaid)
 * - Projects (Pro/Max)
 *
 * Key differences from ChatGPT:
 * - Input is contenteditable (ProseMirror) rather than textarea
 * - Extended thinking with visible thinking section
 * - Artifacts panel for code/documents/React previews
 * - Projects feature for Pro/Max users
 * - URL structure: /chat/{uuid} for conversations, /new for new chat
 *
 * @see ../docs/Claude.design.md for the historical design.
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
  type ListChatsOptions,
  type ChatSummary,
  type LoginStatus,
  type ExportFormat,
  type ExportedChat,
  type ArtifactInfo,
  type ArtifactType,
  type UsageRecord,
  type CapabilityNotice,
  type DeepResearchOptions,
} from '../types.js';
import { describeComposerState } from '../composer-state.js';
import { adapterTrace } from '../trace.js';
import {
  readClaudeLatestReply,
  isClaudeLimitWarning,
  type ClaudeTranscriptSnapshot,
} from './transcript-dom.js';
import {
  claudeSelectors,
  claudeAuthSelectors,
  claudeHistorySelectors,
  claudeThinkingSelectors,
  claudeArtifactSelectors,
  claudeFeatureSelectors,
  claudeExportSelectors,
} from './selectors.js';
export { getClaudeUsageInfo, parseClaudeUsageMeters } from './usage.js';
import { ChatError } from '../errors.js';
import { getClaudeUsageInfo } from './usage.js';

/**
 * Project information for Claude's Projects feature.
 */
export interface ProjectInfo {
  /** Unique identifier for the project */
  id: string;
  /** Project name/title */
  name: string;
  /** Optional project description */
  description?: string;
}

/**
 * MCP server status information.
 */
export interface McpServerInfo {
  /** Server name */
  name: string;
  /** Connection status */
  connected: boolean;
  /** Tools provided by this server */
  tools?: string[];
}

/**
 * Claude-specific service interface extending the base adapter.
 * Provides methods for extended thinking, artifacts, projects, and MCP.
 */
export interface ClaudeService {
  /** Set extended thinking budget (1024-128000 tokens) */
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

/**
 * Parse artifact type from a type attribute string.
 *
 * @param typeAttr - The type attribute value from the artifact element
 * @returns Parsed ArtifactType object
 */
function parseArtifactType(typeAttr: string): ArtifactType {
  switch (typeAttr.toLowerCase()) {
    case 'code':
      return { type: 'code', language: 'unknown' };
    case 'document':
      return { type: 'document' };
    case 'html':
      return { type: 'html' };
    case 'svg':
      return { type: 'svg' };
    case 'mermaid':
      return { type: 'mermaid' };
    case 'react':
      return { type: 'react' };
    case 'markdown':
      return { type: 'markdown' };
    default:
      return { type: 'other', name: typeAttr };
  }
}

/**
 * Claude.ai adapter for browser automation.
 * Extends ChatServiceAdapter to provide Claude-specific functionality.
 *
 * This adapter automates the Claude web interface at https://claude.ai
 * for prompt submission, response streaming, and conversation management.
 */
export class ClaudeAdapter extends ChatServiceAdapter implements ClaudeService {
  /** Unique service identifier */
  readonly serviceId = 'claude';

  /** Human-readable service name */
  readonly displayName = 'Claude';

  /** Primary URL for the Claude web interface */
  readonly primaryUrl = 'https://claude.ai';

  /** Claude conversations live at `/chat/{id}`. */
  protected conversationUrlSegment(): string {
    return 'chat';
  }

  /**
   * Features supported by Claude on free tier.
   * Additional features (ExtendedThinking, ModelSelection, McpIntegration)
   * are available on Pro/Max tiers and may be detected dynamically.
   */
  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.WebSearch,
    ChatFeature.FileUpload,
    ChatFeature.Artifacts,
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
    return ClaudeAdapter.SUPPORTED_FEATURES.has(feature);
  }

  /**
   * Get all supported features.
   *
   * @returns Set of supported features
   */
  supportedFeatures(): Set<ChatFeature> {
    return new Set(ClaudeAdapter.SUPPORTED_FEATURES);
  }

  /**
   * Get available models on Claude.
   * Returns models available on free tier; Pro/Max users have additional options.
   *
   * @returns Array of available models
   */
  availableModels(): ModelInfo[] {
    return [
      {
        id: 'opus',
        displayName: 'Claude Opus',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: true,
      },
      {
        id: 'sonnet',
        displayName: 'Claude Sonnet',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: false,
      },
      {
        id: 'haiku',
        displayName: 'Claude Haiku',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
    ];
  }

  // ============================================================================
  // Selectors
  // ============================================================================

  inputSelector(): Selector {
    return claudeSelectors.input;
  }

  submitSelector(): Selector {
    return claudeSelectors.submit;
  }

  stopSelector(): Selector | null {
    return claudeSelectors.stop;
  }

  responseContainerSelector(): Selector {
    return claudeSelectors.responseContainer;
  }

  messageSelector(role: MessageRole): Selector {
    switch (role) {
      case MessageRole.User:
        return claudeSelectors.userMessage;
      case MessageRole.Assistant:
        return claudeSelectors.assistantMessage;
      case MessageRole.System:
        return claudeSelectors.systemMessage;
    }
  }

  streamingIndicatorSelector(): Selector | null {
    return claudeSelectors.streamingIndicator;
  }

  sidebarSelector(): Selector {
    return claudeHistorySelectors.sidebar;
  }

  chatItemSelector(): Selector {
    return claudeHistorySelectors.chatItem;
  }

  newChatSelector(): Selector {
    return claudeHistorySelectors.newChat;
  }

  // ============================================================================
  // Authentication (M-Claude-0)
  // ============================================================================

  /**
   * Collect Claude usage-limit telemetry from Settings > Usage.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns Usage telemetry for the current authenticated account
   */
  async getUsageInfo(frame: Frame): Promise<UsageRecord> {
    return getClaudeUsageInfo(frame);
  }

  /**
   * Verify the login status for Claude.
   * Checks for logged-in indicators (user menu, avatar) or
   * logged-out indicators (login button, sign up button).
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns Login status indicating authenticated, not_authenticated, or unknown
   */
  async verifyLogin(frame: Frame): Promise<LoginStatus> {
    // Logged-out indicators FIRST, as for the other providers: a login wall is
    // the stronger signal, and checking it first keeps a signed-out page that
    // happens to carry an avatar-like element from passing as signed in
    // (specs/Encrypted-Chat-History-Database.md §6.5).
    for (const selector of claudeAuthSelectors.loggedOut) {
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

    // A signed-out visit to claude.ai lands on its login route.
    const landedUrl = typeof frame.url === 'function' ? frame.url() : '';
    if (/^https:\/\/claude\.ai\/login(?:[/?#]|$)/.test(landedUrl)) {
      return { status: 'not_authenticated' };
    }

    // Check for logged-in indicators
    for (const selector of claudeAuthSelectors.loggedIn) {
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

    // URL-based fallback: if the page loaded to an authenticated route
    // (e.g., /new, /chat/*, /settings) rather than being redirected to /login,
    // the user's session cookies are valid.
    const currentUrl = frame.url();
    if (
      currentUrl.includes('claude.ai/new') ||
      currentUrl.includes('claude.ai/chat/') ||
      currentUrl.includes('claude.ai/settings') ||
      currentUrl.includes('claude.ai/project/')
    ) {
      const username = await this.extractUsername(frame);
      return { status: 'authenticated', username };
    }

    // Neither logged-in nor logged-out indicators found
    return { status: 'unknown' };
  }

  /**
   * Attempt to extract the username from the profile area.
   * This is a best-effort operation; returns undefined if username cannot be found.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns The username if found, undefined otherwise
   */
  private async extractUsername(frame: Frame): Promise<string | undefined> {
    try {
      // Try to find username in user menu or account menu
      const userMenu = await frame.$('[data-testid="user-menu"]');
      if (userMenu) {
        const text = await userMenu.textContent();
        if (text && text.trim()) {
          return text.trim();
        }
      }

      // Try to find username in account menu
      const accountMenu = await frame.$('[data-testid="account-menu"]');
      if (accountMenu) {
        const text = await accountMenu.textContent();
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
   * Controls how often we check for new DOM mutations during streaming.
   */
  private static readonly STREAMING_POLL_INTERVAL_MS = 50;

  /** How long a submitted prompt may take to appear as a turn. */
  private static readonly SUBMIT_LANDING_TIMEOUT_MS = 60000;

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
   *    - Yields 'thinking_delta' if extended thinking content is detected
   *    - Yields 'artifact_start/delta/end' events for artifacts
   * 6. Yields 'completed' when stop button disappears
   *
   * @param frame - The Playwright Frame containing the Claude UI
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
    const notices: CapabilityNotice[] = [];

    // Step 0: the reasoning effort. Claude keeps the last-used effort, so the
    // requested one is set on every submit; a missing level falls back to the
    // highest offered and is reported, never fatal.
    if (options?.mode) {
      const notice = await this.selectEffort(frame, options.mode);
      if (notice) notices.push(notice);
    }

    // The turns already on the page (a continued conversation), so the reply
    // is read only from a turn that appears after this submit.
    const baseline = await this.readTranscript(frame);

    // Step 1: Type the prompt into the input field (contenteditable)
    await this.typeIntoInput(frame, prompt);

    // Step 2: Click the send button, fall back to pressing Enter
    try {
      await this.clickSubmit(frame);
    } catch {
      // Send button selector may be stale — press Enter as fallback
      await frame.page().keyboard.press('Enter');
    }

    // Step 3: Yield 'started' event
    yield { event: 'started', timestamp: new Date() } as ChatStreamEvent;

    // Step 4: Poll the transcript. Only the latest assistant turn, and only
    // once it is newer than the baseline, is read (transcript-dom.ts): the
    // user's own turn and its "just now" timestamp are never the answer.
    // Deep modes (Research, Max effort) think for minutes before the first
    // token and pause between bursts, so they wait longer for both.
    const patient = options?.deepResearch === true || /deep|xthink/i.test(options?.mode ?? '');
    const stabilityThresholdMs = patient ? 30000 : 2000;
    const maxWaitForResponseMs = patient ? timeout : Math.min(timeout, 60000);
    let lastContent = '';
    let lastChangeTime = Date.now();
    let responseAppeared = false;

    const submitDeadline = Date.now() + ClaudeAdapter.SUBMIT_LANDING_TIMEOUT_MS;
    let lastTraceAt = 0;
    adapterTrace(
      'claude',
      `submitted (mode=${options?.mode ?? '-'}, baseline turns ${baseline.userTurns}/${baseline.assistantTurns})`,
    );
    while (Date.now() - startTime < timeout) {
      const snap = await this.readTranscript(frame);
      const isNewTurn = snap.assistantTurns > baseline.assistantTurns;
      if (Date.now() - lastTraceAt > 10000) {
        lastTraceAt = Date.now();
        adapterTrace(
          'claude',
          `poll: ${JSON.stringify({ ...snap, text: snap.text.length, failure: snap.failure?.length ?? 0, warning: snap.warning?.length ?? 0 })} url=${new URL(frame.url()).pathname}`,
        );
      }

      // The prompt must land (a new human turn) within a minute, whatever the
      // mode: a patient wait for a reply to a prompt that was never sent is a
      // silent hang until the timeout.
      if (snap.userTurns <= baseline.userTurns && !isNewTurn && Date.now() > submitDeadline) {
        const state = await describeComposerState(frame);
        throw ChatError.streamingError(
          `Claude did not accept the prompt within ${ClaudeAdapter.SUBMIT_LANDING_TIMEOUT_MS / 1000}s ` +
            `(no new turn in the transcript). Page state: ${state}`,
        );
      }

      if (isNewTurn && !snap.text && isClaudeLimitWarning(snap.warning) && !snap.streaming) {
        // The account cannot answer at all right now: a typed outcome, not a
        // missing element and not an empty answer.
        throw ChatError.capabilityUnavailable({
          capability: options?.deepResearch ? 'deep-research' : (options?.mode ?? 'chat'),
          requested: 'reply',
          reason: 'usage_limit',
          message: `Claude answered "${snap.warning}" (the account's usage limit is reached)`,
        });
      }

      // The reply failed outside any assistant turn (the turn opened, then was
      // removed, and the outcome is announced in the page's failure regions).
      if (snap.failure && !snap.streaming && !(isNewTurn && snap.text)) {
        if (isClaudeLimitWarning(snap.failure)) {
          throw ChatError.capabilityUnavailable({
            capability: options?.deepResearch ? 'deep-research' : (options?.mode ?? 'chat'),
            requested: 'reply',
            reason: 'usage_limit',
            message: `Claude reported "${snap.failure}" (the account's usage limit is reached)`,
          });
        }
        if (snap.userTurns > baseline.userTurns && !isNewTurn) {
          throw ChatError.streamingError(`Claude reported a failed reply: "${snap.failure}"`, true);
        }
      }

      const content = isNewTurn ? snap.text : '';
      if (content) {
        if (content !== lastContent) {
          const delta =
            lastContent && content.startsWith(lastContent)
              ? content.substring(lastContent.length)
              : content;
          responseAppeared = true;
          if (delta.trim()) {
            yield { event: 'text_delta', content: delta } as ChatStreamEvent;
          }
          lastContent = content;
          lastChangeTime = Date.now();
        } else if (!snap.streaming && Date.now() - lastChangeTime > stabilityThresholdMs) {
          break;
        }
      } else if (!responseAppeared && Date.now() - startTime > maxWaitForResponseMs) {
        // No response appeared within the wait period
        break;
      }

      await new Promise(resolve => setTimeout(resolve, ClaudeAdapter.STREAMING_POLL_INTERVAL_MS));
    }

    // Step 5: Yield 'completed' with the last full snapshot as the
    // authoritative answer (a re-rendered answer is not always an extension
    // of the previous snapshot, so accumulated deltas can repeat text).
    const durationMs = Date.now() - startTime;
    yield {
      event: 'completed',
      durationMs,
      content: lastContent,
      ...(notices.length > 0 ? { notices } : {}),
    } as ChatStreamEvent;
  }

  /** Read the transcript (see transcript-dom.ts); an evaluation failure reads as empty. */
  private async readTranscript(frame: Frame): Promise<ClaudeTranscriptSnapshot> {
    return frame.evaluate(readClaudeLatestReply).catch(() => ({
      userTurns: 0,
      assistantTurns: 0,
      text: '',
      streaming: false,
      warning: null,
      failure: null,
    }));
  }

  /**
   * `ah ask` thinking level → Claude "Effort" submenu label. Effort is the
   * reasoning budget of the selected model; the model itself is left as the
   * user (or `--model`) chose it.
   */
  private static readonly EFFORT_LABELS: Record<string, string> = {
    instant: 'Low',
    think: 'High',
    xthink: 'Extra',
    'deep-think': 'Max',
  };

  /** Effort levels from highest to lowest (fallback order). */
  private static readonly EFFORT_ORDER = ['Max', 'Extra', 'High', 'Medium', 'Low'];

  /**
   * Select the composer reasoning effort (2026-12-02 UI: the
   * `[data-testid="model-selector-dropdown"]` menu has an "Effort" submenu of
   * `menuitemradio` rows Low · Medium · High · Extra · Max).
   *
   * Never fails the request: when the requested level is not offered (or is
   * disabled), the highest offered level below it is selected and a
   * {@link CapabilityNotice} describing the fallback is returned.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param level - `ah ask` thinking level or a literal effort label
   * @returns A notice when the request could not be honoured, otherwise null
   */
  async selectEffort(frame: Frame, level: string): Promise<CapabilityNotice | null> {
    const target = ClaudeAdapter.EFFORT_LABELS[level] ?? level;
    const page = frame.page();
    const capability = level in ClaudeAdapter.EFFORT_LABELS ? level : 'effort';
    const close = async () => {
      for (let i = 0; i < 3; i++) {
        const open = await frame
          .locator('[role="menu"]')
          .count()
          .catch(() => 0);
        if (open === 0) break;
        await page.keyboard.press('Escape').catch(() => undefined);
        await new Promise(r => setTimeout(r, 250));
      }
    };
    const notOffered = (offered: string[]): CapabilityNotice => ({
      capability,
      requested: target,
      reason: 'not_offered',
      message:
        offered.length > 0
          ? `Claude effort "${target}" is not offered on this account (offered: ${offered.join(', ')})`
          : `Claude effort control not found; answered at the account's default effort`,
    });

    try {
      const button = frame.locator(claudeFeatureSelectors.modelEffortButton).first();
      await button.waitFor({ state: 'visible', timeout: 15000 });
      await button.click();
      const effortRow = frame.locator('[role="menu"] [role="menuitem"]', { hasText: /^\s*Effort/ });
      await effortRow.first().waitFor({ state: 'visible', timeout: 5000 });
      await effortRow.first().hover();
      await effortRow.first().click();
      await frame
        .locator('[role="menuitemradio"]', { hasText: /^\s*(Low|Medium|High|Extra|Max)/ })
        .first()
        .waitFor({ state: 'visible', timeout: 5000 });
    } catch {
      await close();
      return notOffered([]);
    }

    // Read the offered levels (text minus icon-font glyphs and descriptors).
    const offered = await frame.evaluate(
      (levels: string[]) =>
        Array.from(document.querySelectorAll('[role="menuitemradio"]'))
          .map(el => {
            const text = (el.textContent || '').replace(/[\uE000-\uF8FF]/g, '').trim();
            const label = levels.find(l => text.startsWith(l));
            return label ? { label, disabled: el.getAttribute('aria-disabled') === 'true' } : null;
          })
          .filter((x): x is { label: string; disabled: boolean } => x !== null),
      ClaudeAdapter.EFFORT_ORDER,
    );
    const usable = offered.filter(o => !o.disabled).map(o => o.label);

    let chosen: string | undefined = usable.includes(target) ? target : undefined;
    let notice: CapabilityNotice | null = null;
    if (!chosen) {
      const from = Math.max(0, ClaudeAdapter.EFFORT_ORDER.indexOf(target));
      chosen = ClaudeAdapter.EFFORT_ORDER.slice(from).find(l => usable.includes(l)) ?? usable[0];
      const disabled = offered.some(o => o.label === target && o.disabled);
      notice = {
        ...notOffered(offered.map(o => o.label)),
        ...(disabled
          ? {
              reason: 'quota_exhausted' as const,
              message: `Claude effort "${target}" is disabled on this account right now`,
            }
          : {}),
        ...(chosen ? { used: chosen } : {}),
      };
      if (chosen) notice.message += `; used "${chosen}"`;
    }
    adapterTrace(
      'claude',
      `effort "${target}": offered=${JSON.stringify(offered)} chosen=${chosen ?? '-'}`,
    );
    if (chosen) {
      await frame
        .locator('[role="menuitemradio"]', { hasText: new RegExp(`^\\s*${chosen}`) })
        .first()
        .click()
        .catch(() => undefined);
    }
    await close();
    return notice;
  }

  /**
   * Start a Claude Research run: turn on "Research" in the composer "+" menu
   * (2026-12-02: `[data-testid="add-menu-research"]`, a `menuitemcheckbox`),
   * then submit and wait patiently for the report.
   *
   * @throws ChatError 'CapabilityUnavailable' when the account offers no Research toggle
   */
  override async *startDeepResearch(
    frame: Frame,
    query: string,
    options?: DeepResearchOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    const page = frame.page();
    let enabled = false;
    try {
      const plus = frame.locator(claudeFeatureSelectors.composerPlusButton).first();
      await plus.waitFor({ state: 'visible', timeout: 15000 });
      await plus.click();
      const toggle = frame.locator(claudeFeatureSelectors.researchToggle).first();
      await toggle.waitFor({ state: 'visible', timeout: 5000 });
      if ((await toggle.getAttribute('aria-checked')) !== 'true') {
        await toggle.click();
      }
      enabled = true;
    } catch {
      enabled = false;
    }
    await page.keyboard.press('Escape').catch(() => undefined);
    if (!enabled) {
      throw ChatError.capabilityUnavailable({
        capability: 'deep-research',
        requested: 'Research',
        reason: 'not_offered',
        message: 'Claude offers no Research toggle on this account (composer "+" menu)',
      });
    }
    yield {
      event: 'research_plan_created',
      steps: [{ index: 0, description: 'Claude Research', query }],
      estimatedDurationMs: options?.maxDurationMs,
    } as ChatStreamEvent;
    yield* this.submitPrompt(frame, query, {
      timeout: options?.maxDurationMs ?? 30 * 60 * 1000,
      deepResearch: true,
    });
  }

  /**
   * The account's plan, from claude.ai's organizations endpoint: the chat
   * organization's `rate_limit_tier` (e.g. `default_claude_max_20x`).
   */
  override async detectAccount(frame: Frame): Promise<{ email?: string; plan?: string } | null> {
    return frame
      .evaluate(async () => {
        const res = await fetch('/api/organizations', { credentials: 'include' });
        if (!res.ok) return null;
        const orgs = (await res.json()) as Array<{
          rate_limit_tier?: string;
          capabilities?: string[];
        }>;
        const chat = orgs.find(o => (o.capabilities ?? []).includes('chat')) ?? orgs[0];
        return chat?.rate_limit_tier ? { plan: chat.rate_limit_tier } : null;
      })
      .catch(() => null);
  }

  /**
   * Check if a response is currently being generated.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns True if streaming is in progress (stop button visible)
   */
  async isStreaming(frame: Frame): Promise<boolean> {
    if ((await this.readTranscript(frame)).streaming) {
      return true;
    }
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
   * @param frame - The Playwright Frame containing the Claude UI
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
   * @param frame - The Playwright Frame containing the Claude UI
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

      // Check for artifacts in assistant messages
      let artifacts: ArtifactInfo[] | undefined;
      if (role === MessageRole.Assistant) {
        const artifactElements = await element.$$('[data-testid="artifact-container"]');
        if (artifactElements.length > 0) {
          artifacts = [];
          for (const artifactEl of artifactElements) {
            const artifactId = await artifactEl.getAttribute('data-artifact-id');
            const typeAttr = await artifactEl.getAttribute('data-artifact-type');
            const titleEl = await artifactEl.$('[data-testid="artifact-title"]');
            const title = titleEl ? await titleEl.textContent() : undefined;

            if (artifactId && typeAttr) {
              artifacts.push({
                id: artifactId,
                artifactType: parseArtifactType(typeAttr),
                title: title?.trim() || undefined,
              });
            }
          }
        }
      }

      messages.push({
        role,
        content,
        id,
        artifacts,
      });
    }

    if (messages.length > 0) {
      return messages;
    }

    // Fallback for current Claude UI where turns use [data-testid="user-message"] /
    // .font-user-message and .font-claude-message / .font-claude-response.
    const fallbackTurns = await frame
      .evaluate(() => {
        const nodes = Array.from(
          document.querySelectorAll(
            '[data-testid="user-message"], .font-user-message, .font-claude-message, .font-claude-response, [data-testid="chat-message-content"]',
          ),
        ) as HTMLElement[];
        // Filter out nested duplicates
        const topNodes = nodes.filter(
          el => !nodes.some(other => other !== el && other.contains(el)),
        );
        const out: { role: 'user' | 'assistant'; content: string }[] = [];
        for (const el of topNodes) {
          const testId = el.getAttribute('data-testid') || '';
          const cls = el.className || '';
          const isUser =
            testId.includes('user') ||
            cls.includes('font-user-message') ||
            !!el.closest('[data-testid="user-message"], .font-user-message');
          const content = (el.textContent || '').trim();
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
  // Chat History (M-Claude-1, M-Claude-2, M-Claude-3)
  // ============================================================================

  /**
   * List available chat sessions from the sidebar.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param options - Optional listing options (limit, etc.)
   * @returns Array of ChatSummary objects representing available chats
   */
  async listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    // Scrape the sidebar's `/chat/{id}` anchors via the shared base helper (which
    // extracts ids through `conversationIdFromUrl` and applies dedup + limit).
    return this.listChatsFromSidebar(frame, options);
  }

  /**
   * Enumerate all Claude conversation threads via in-page `/api/organizations/{orgId}/chat_conversations`
   * combined with sidebar anchor scraping.
   */
  override async listThreads(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    const apiItems = await frame
      .evaluate(async () => {
        const out: { id: string; title?: string; url?: string }[] = [];
        const seen = new Set<string>();
        try {
          const orgResp = await fetch('/api/organizations', {
            credentials: 'include',
            headers: { Accept: 'application/json' },
          });
          if (orgResp.ok) {
            const orgs = (await orgResp.json()) as Array<{ uuid?: string }>;
            if (Array.isArray(orgs)) {
              for (const org of orgs) {
                if (!org?.uuid) continue;
                const convResp = await fetch(`/api/organizations/${org.uuid}/chat_conversations`, {
                  credentials: 'include',
                  headers: { Accept: 'application/json' },
                });
                if (!convResp.ok) continue;
                const convs = (await convResp.json()) as Array<{
                  uuid?: string;
                  name?: string;
                  summary?: string;
                }>;
                if (!Array.isArray(convs)) continue;
                for (const c of convs) {
                  if (!c?.uuid || seen.has(c.uuid)) continue;
                  seen.add(c.uuid);
                  out.push({
                    id: c.uuid,
                    title: (c.name || c.summary || '').trim() || undefined,
                    url: `https://claude.ai/chat/${c.uuid}`,
                  });
                }
              }
            }
          }
        } catch {
          /* fall through to DOM */
        }
        return out;
      })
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
    // Claude uses /chat/{uuid} URL structure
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
      // Default to production Claude URL
      chatUrl = `https://claude.ai/chat/${chatId}`;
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
      if (pageTitle && !pageTitle.includes('Claude')) {
        title = pageTitle.replace(' | Claude', '').trim();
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
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns A new ChatSession with no messages
   */
  async newChat(frame: Frame): Promise<ChatSession> {
    // Try to click the new chat button or navigate directly
    const newChatSelectorObj = this.newChatSelector() as SelectorBuilder;

    try {
      const newChatButton = await newChatSelectorObj.waitOn(frame, { timeout: 5000 });
      await newChatButton.click();
    } catch {
      // Fallback: navigate directly to /new
      // Resolve to absolute URL for mock server compatibility
      const currentUrl = frame.url();
      let newChatUrl: string;

      if (currentUrl && currentUrl !== 'about:blank') {
        try {
          const baseUrl = new URL(currentUrl);
          newChatUrl = new URL('/new', baseUrl.origin).toString();
        } catch {
          newChatUrl = '/new';
        }
      } else {
        newChatUrl = 'https://claude.ai/new';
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
  // Model Selection (M-Claude-6)
  // ============================================================================

  /**
   * Get the currently selected model.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns Model ID or null if unknown
   */
  async currentModel(frame: Frame): Promise<string | null> {
    const modelSelector = await frame.$(claudeFeatureSelectors.modelSelector);
    if (!modelSelector) {
      return null;
    }

    const dataModel = await modelSelector.getAttribute('data-current-model');
    if (dataModel) {
      return dataModel;
    }

    const textContent = await modelSelector.textContent();
    if (!textContent) {
      return null;
    }

    const displayName = textContent.trim().toLowerCase();

    const displayNameToId: Record<string, string> = {
      'claude opus': 'opus',
      opus: 'opus',
      'claude sonnet': 'sonnet',
      sonnet: 'sonnet',
      'claude haiku': 'haiku',
      haiku: 'haiku',
    };

    if (displayNameToId[displayName]) {
      return displayNameToId[displayName];
    }

    for (const [name, id] of Object.entries(displayNameToId)) {
      if (displayName.includes(name)) {
        return id;
      }
    }

    return null;
  }

  /**
   * Select a specific model.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param modelId - ID of the model to select (opus, sonnet, haiku)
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
    const modelSelector = await frame.$(claudeFeatureSelectors.modelSelector);
    if (!modelSelector) {
      throw ChatError.elementNotFound('Model selector', claudeFeatureSelectors.modelSelector);
    }

    await modelSelector.click();

    // Wait for and click the model option
    const modelOptionSelector = `[data-testid="model-option-${modelId}"]`;
    try {
      await frame.waitForSelector(modelOptionSelector, {
        state: 'visible',
        timeout: 10000,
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
  // Extended Thinking (M-Claude-7)
  // ============================================================================

  /**
   * Enable or disable extended thinking.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param enabled - Whether to enable extended thinking
   * @param budget - Optional token budget for thinking (1024-128000)
   */
  async setExtendedThinking(frame: Frame, enabled: boolean, budget?: number): Promise<void> {
    const thinkingToggle = await frame.$(claudeThinkingSelectors.thinkingToggle);
    if (!thinkingToggle) {
      throw ChatError.elementNotFound('Thinking toggle', claudeThinkingSelectors.thinkingToggle);
    }

    // Check current state
    const isEnabled = (await thinkingToggle.getAttribute('aria-pressed')) === 'true';

    if (isEnabled !== enabled) {
      await thinkingToggle.click();
      await frame.page()?.waitForTimeout(100);
    }

    // Set budget if provided and thinking is enabled
    if (enabled && budget !== undefined) {
      await this.setThinkingBudget(frame, budget);
    }
  }

  /**
   * Set extended thinking budget (1024-128000 tokens).
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param tokens - Token budget for thinking
   */
  async setThinkingBudget(frame: Frame, tokens: number): Promise<void> {
    if (tokens < 1024 || tokens > 128000) {
      throw new ChatError('ServiceError', 'Thinking budget must be 1024-128000', { tokens });
    }

    // Open the thinking dropdown if there is one
    const dropdown = await frame.$(claudeThinkingSelectors.thinkingDropdown);
    if (dropdown) {
      await dropdown.click();

      // Find and set the budget input
      const budgetInput = await frame.$(claudeThinkingSelectors.thinkingBudgetInput);
      if (budgetInput) {
        await budgetInput.fill(tokens.toString());
      }
    }
  }

  /**
   * Get thinking content from the last response.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns Thinking content or null if not available
   */
  async getThinkingContent(frame: Frame): Promise<string | null> {
    const thinkingContent = await frame.$(claudeThinkingSelectors.thinkingContent);
    if (!thinkingContent) {
      return null;
    }

    // Expand if collapsed
    const expandButton = await frame.$(claudeThinkingSelectors.thinkingExpandButton);
    if (expandButton) {
      const isExpanded = (await expandButton.getAttribute('aria-expanded')) === 'true';
      if (!isExpanded) {
        await expandButton.click();
        await frame.page()?.waitForTimeout(100);
      }
    }

    return await thinkingContent.textContent();
  }

  // ============================================================================
  // Artifacts (M-Claude-8, M-Claude-9)
  // ============================================================================

  /**
   * List artifacts in current chat.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns Array of artifact info
   */
  async listArtifacts(frame: Frame): Promise<ArtifactInfo[]> {
    const containers = await frame.$$(claudeArtifactSelectors.container);
    const artifacts: ArtifactInfo[] = [];

    for (const container of containers) {
      const id = await container.getAttribute('data-artifact-id');
      const typeAttr = await container.getAttribute('data-artifact-type');
      const titleEl = await container.$(claudeArtifactSelectors.title);
      const title = titleEl ? await titleEl.textContent() : undefined;

      if (id && typeAttr) {
        artifacts.push({
          id,
          artifactType: parseArtifactType(typeAttr),
          title: title?.trim() || undefined,
        });
      }
    }

    return artifacts;
  }

  /**
   * Open artifact panel for specific artifact.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param artifactId - ID of the artifact to open
   */
  async openArtifact(frame: Frame, artifactId: string): Promise<void> {
    const artifact = await frame.$(`[data-artifact-id="${artifactId}"]`);
    if (artifact) {
      await artifact.click();
    }
  }

  /**
   * Run artifact (for executable artifacts like React).
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param artifactId - ID of the artifact to run
   */
  async runArtifact(frame: Frame, artifactId: string): Promise<void> {
    await this.openArtifact(frame, artifactId);

    // Wait for panel to open
    await frame.page()?.waitForTimeout(200);

    const runButton = await frame.$(claudeArtifactSelectors.runButton);
    if (runButton) {
      await runButton.click();
    }
  }

  // ============================================================================
  // Projects (M-Claude-10)
  // ============================================================================

  /**
   * List projects.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns Array of project info
   */
  async listProjects(frame: Frame): Promise<ProjectInfo[]> {
    // Click project selector to open the list
    const projectSelector = await frame.$(claudeFeatureSelectors.projectSelector);
    if (!projectSelector) {
      return [];
    }

    await projectSelector.click();

    // Wait for project list
    try {
      await frame.waitForSelector(claudeFeatureSelectors.projectList, {
        state: 'visible',
        timeout: 5000,
      });
    } catch {
      return [];
    }

    // Get project items
    const projectItems = await frame.$$(claudeFeatureSelectors.projectItem);
    const projects: ProjectInfo[] = [];

    for (const item of projectItems) {
      const id = await item.getAttribute('data-project-id');
      const name = await item.textContent();

      if (id && name) {
        projects.push({
          id,
          name: name.trim(),
        });
      }
    }

    // Close the dropdown
    const page = frame.page();
    if (page) {
      await page.keyboard.press('Escape');
    }

    return projects;
  }

  /**
   * Select project.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param projectId - ID of the project to select
   */
  async selectProject(frame: Frame, projectId: string): Promise<void> {
    // Navigate to the project URL
    await frame.goto(`https://claude.ai/project/${projectId}`, { waitUntil: 'domcontentloaded' });
  }

  /**
   * Get MCP server status.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @returns Array of MCP server info
   */
  async mcpStatus(_frame: Frame): Promise<McpServerInfo[]> {
    // MCP status is typically not exposed in the web UI
    // This would require checking the MCP settings page
    return [];
  }

  // ============================================================================
  // Chat Export (M-Claude-11)
  // ============================================================================

  /**
   * Export a chat conversation.
   *
   * Note: Claude's export functionality is on the privacy settings page.
   * This method navigates there and verifies the export button exists.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param _chatId - The chat ID (unused, Claude exports all chats)
   * @param _format - The export format (unused)
   * @returns Export result indicating export is available
   */
  async exportChat(frame: Frame, _chatId: string, _format: ExportFormat): Promise<ExportedChat> {
    const currentUrl = frame.url();
    const isOnPrivacyPage = currentUrl.includes('/settings/privacy');

    if (!isOnPrivacyPage) {
      // Navigate to privacy settings
      let settingsUrl: string;
      if (currentUrl.includes('claude.ai')) {
        settingsUrl = 'https://claude.ai/settings/privacy';
      } else {
        try {
          const parsedUrl = new URL(currentUrl);
          settingsUrl = `${parsedUrl.origin}/claude/settings/privacy`;
        } catch {
          settingsUrl = 'https://claude.ai/settings/privacy';
        }
      }

      await frame.goto(settingsUrl, { waitUntil: 'domcontentloaded' });
    }

    // Wait for export button
    try {
      await frame.waitForSelector(claudeExportSelectors.exportButton, {
        state: 'visible',
        timeout: 10000,
      });
    } catch {
      throw ChatError.elementNotFound('Export button', claudeExportSelectors.exportButton);
    }

    const exportButton = await frame.$(claudeExportSelectors.exportButton);
    if (!exportButton) {
      throw ChatError.elementNotFound('Export button', claudeExportSelectors.exportButton);
    }

    return {
      format: { type: 'json' },
      content: JSON.stringify({
        status: 'export_available',
        message:
          'Claude export is available. Clicking the export button will send an email with your chat data.',
        instructions: 'To export, manually click the Export button in the Claude UI.',
      }),
      filename: 'claude-export-stub.json',
    };
  }

  // ============================================================================
  // Web Search Toggle
  // ============================================================================

  /**
   * Enable or disable web search.
   *
   * @param frame - The Playwright Frame containing the Claude UI
   * @param enabled - Whether to enable web search
   */
  async setWebSearch(frame: Frame, enabled: boolean): Promise<void> {
    const searchToggle = await frame.$(claudeFeatureSelectors.webSearchToggle);
    if (!searchToggle) {
      throw ChatError.elementNotFound('Web search toggle', claudeFeatureSelectors.webSearchToggle);
    }

    const isEnabled = (await searchToggle.getAttribute('aria-pressed')) === 'true';

    if (isEnabled !== enabled) {
      await searchToggle.click();
      await frame.page()?.waitForTimeout(100);
    }
  }
}

// Re-export selectors for direct access
export {
  claudeSelectors,
  claudeAuthSelectors,
  claudeHistorySelectors,
  claudeThinkingSelectors,
  claudeArtifactSelectors,
  claudeFeatureSelectors,
  claudeExportSelectors,
} from './selectors.js';

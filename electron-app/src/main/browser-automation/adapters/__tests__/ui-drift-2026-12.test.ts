/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Regression tests for the chat-service UI drift observed on 2026-12-02.
 *
 * The DOM fixtures reproduce the structure read from the live services that
 * day (attributes and nesting kept, styling and unrelated chrome dropped; the
 * prompt is the trivial one the live checks sent). The in-page readers run in
 * real headless Chromium against them; the mapping functions are pure.
 *
 * - Claude: `ah ask` returned "Reply with the single word PONG.just now" — the
 *   user's own turn plus its timestamp — instead of the reply.
 * - ChatGPT: `--deep-think` failed although the power slider reached "Pro",
 *   because the label was read from a class that no longer exists.
 * - Gemini: `--deep-think` failed because the Gemini 4 picker has no Deep
 *   Think row.
 * - Grok: replies were never read (the answer body lost its class).
 */

import { test, expect } from '@playwright/test';
import type { Browser, Page } from 'playwright';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { launchTestBrowser } from './test-browser-utils.js';
import { readClaudeLatestReply, isClaudeLimitWarning } from '../claude/transcript-dom.js';
import { readChatGptPowerSlider, chatGptLevelFallbackNotice } from '../chatgpt/intelligence.js';
import { planGeminiThinking } from '../gemini/thinking.js';
import { GROK_ANSWER_BODY_SELECTOR } from '../grok/selectors.js';
import {
  CAPABILITY_CACHE_FILE,
  DEFAULT_CAPABILITY_COOLDOWN_SECS,
  capabilityCooldownSecs,
  describeModelWithNotices,
  isCapabilityInCooldown,
  readCapabilityCache,
  recordCapabilityObservation,
} from '../../capability-cache.js';

// ---------------------------------------------------------------------------
// Fixtures (claude.ai / chatgpt.com / grok.com, 2026-12-02)
// ---------------------------------------------------------------------------

const PROMPT = 'Reply with the single word PONG.';

const claudeHumanTurn = `
<div data-testid="transcript-row" data-index="0">
  <article role="article" data-transcript-row="true" data-perf-row="human" aria-label="Message 1 of 2">
    <h3 data-find-omitted="">You said: ${PROMPT}</h3>
    <div data-cds="UserMessage">
      <div><div data-testid="user-message"><p dir="auto">${PROMPT}</p></div></div>
      <div data-cds="MessageActions" role="toolbar" aria-label="Message actions" data-find-omitted="" data-testid="user-message-actions">
        <time datetime="2026-12-02T12:34:31.102Z">just now</time>
        <button type="button" aria-label="Retry" data-testid="user-message-retry"></button>
        <button type="button" aria-label="Copy" data-testid="action-bar-copy"></button>
      </div>
    </div>
  </article>
</div>`;

const claudeAssistantTurn = (inner: string, streaming = false) => `
<div data-testid="transcript-row" data-index="1" data-last-message="true">
  <article role="article" data-transcript-row="true" data-perf-row="assistant" aria-label="Message 2 of 2">
    <div data-cds="AssistantMessage" data-testid="assistant-message" data-is-streaming="${streaming}">
      <h3 data-find-omitted="" aria-hidden="true">Claude said:</h3>
      ${inner}
    </div>
  </article>
</div>`;

const claudePage = (rows: string) => `<!doctype html><html><body><main>
<div data-testid="transcript-list" role="feed" aria-label="Chat messages">${rows}</div>
<div contenteditable="true" role="textbox" data-testid="chat-input"></div>
</main></body></html>`;

/** The usage-limited reply, as claude.ai rendered it. */
const CLAUDE_USAGE_LIMIT = claudePage(
  claudeHumanTurn +
    claudeAssistantTurn(`<div><div data-empty=""><div><span style="display: contents;">
      <div data-empty-reply-banners=""><div data-cds="Banner" data-testid="message-warning" role="status">
        <span><span data-cds="Icon" aria-hidden="true"></span></span>
        <div><div><div>Usage limit reached</div></div></div>
      </div></div></span></div></div></div>`),
);

/** A human turn with no reply rendered yet (the moment the old reader misfired). */
const CLAUDE_PENDING = claudePage(claudeHumanTurn);

/** An answered turn, with the reply body and an action toolbar. */
const CLAUDE_ANSWERED = claudePage(
  claudeHumanTurn +
    claudeAssistantTurn(`<div><div class="standard-markdown"><p>PONG</p></div></div>
      <div role="toolbar" data-find-omitted=""><button aria-label="Copy">Copy</button><time>just now</time></div>`),
);

const CLAUDE_STREAMING = claudePage(
  claudeHumanTurn +
    claudeAssistantTurn(
      `<div class="standard-markdown"><p>First paragraph.</p><p>Second</p></div>`,
      true,
    ),
);

const chatGptPowerMenu = (status: string, label: string, now: number, max = 4) => `<!doctype html>
<html><body>
<div role="menu" data-state="open">
  <div data-effort-header="true">
    <div role="menuitem" aria-label="Select model"><span data-effort-only="true" data-pro="false">${label}</span></div>
  </div>
  <span aria-live="polite" id="s1" role="status">${status}</span>
  <span id="s2">Use Left and Right arrow keys to adjust power</span>
  <div role="menuitem" aria-describedby="s1 s2" aria-label="Power" data-reasoning-slider="true">
    <div data-model-picker-power-slider="">
      <span data-orientation="horizontal" data-locked="false">
        <span role="slider" aria-valuemin="0" aria-valuemax="${max}" aria-valuenow="${now}"></span>
      </span>
    </div>
  </div>
</div></body></html>`;

const GROK_CONVERSATION = `<!doctype html><html><body>
<div role="log" aria-label="Conversation" data-testid="chat-transcript-scroller">
  <div id="response-1" data-user-message-row="">
    <div role="article" data-testid="user-message" data-message-bubble="">
      <h2 data-no-copy="true">You</h2><span data-bubble-text="">${PROMPT}</span>
    </div>
  </div>
  <div id="response-2">
    <div role="article" data-testid="assistant-message" data-message-bubble="">
      <h2 data-no-copy="true">Grok</h2>
      <div data-testid="conversation-trace-slot"></div>
      <div><div><div data-response-markdown="true"><div data-streamdown-chat-markdown="">
        <div data-markdown-row=""><div><p dir="auto">PONG</p></div></div>
      </div></div></div></div>
    </div>
    <div data-testid="response-footer-actions"><div role="toolbar" aria-label="Response actions">
      <button aria-label="Copy response"></button></div></div>
  </div>
</div></body></html>`;

/** Gemini 4 mode-picker rows as the adapter reads them (normalized text). */
const GEMINI_4_ROWS = [
  'Auto Adapts to your needs',
  'Everyday help 4 Hydrogen',
  'Deeper analysis 4 Neon',
  'Code & complex work 4 Carbon',
  'Thinking level',
];

// ---------------------------------------------------------------------------
// In-page readers (real Chromium)
// ---------------------------------------------------------------------------

test.describe('UI drift 2026-12 — in-page readers', () => {
  let browser: Browser;
  let page: Page;

  test.beforeAll(async () => {
    browser = await launchTestBrowser();
  });
  test.beforeEach(async () => {
    page = await browser.newPage();
  });
  test.afterEach(async () => {
    await page?.close();
  });
  test.afterAll(async () => {
    await browser?.close();
  });

  test('Claude: the user turn and its "just now" are never read as the reply', async () => {
    await page.setContent(CLAUDE_PENDING);
    const snap = await page.evaluate(readClaudeLatestReply);
    expect(snap).toEqual({
      userTurns: 1,
      assistantTurns: 0,
      text: '',
      streaming: false,
      warning: null,
      failure: null,
    });
  });

  test('Claude: a usage-limit banner is a warning, not the answer', async () => {
    await page.setContent(CLAUDE_USAGE_LIMIT);
    const snap = await page.evaluate(readClaudeLatestReply);
    expect(snap.assistantTurns).toBe(1);
    expect(snap.text).toBe('');
    expect(snap.warning).toBe('Usage limit reached');
    expect(isClaudeLimitWarning(snap.warning)).toBe(true);
  });

  test('Claude: a failure announced outside any assistant turn is reported', async () => {
    // Max effort on a usage-limited account (2026-12-02): the assistant turn
    // is removed and only the page's failure regions say why.
    await page.setContent(
      CLAUDE_PENDING.replace(
        '</main>',
        `<span role="status" data-testid="failed-send-status-region"></span>
         <div data-testid="hub-turn-failure-announcer" role="status">Usage limit reached</div></main>`,
      ),
    );
    const snap = await page.evaluate(readClaudeLatestReply);
    expect(snap.assistantTurns).toBe(0);
    expect(snap.failure).toBe('Usage limit reached');
    expect(isClaudeLimitWarning(snap.failure)).toBe(true);
  });

  test('Claude: a warning inside the assistant turn is not a page failure', async () => {
    await page.setContent(CLAUDE_USAGE_LIMIT);
    expect((await page.evaluate(readClaudeLatestReply)).failure).toBeNull();
  });

  test('Claude: an answered turn yields only the answer body', async () => {
    await page.setContent(CLAUDE_ANSWERED);
    const snap = await page.evaluate(readClaudeLatestReply);
    expect(snap.text).toBe('PONG');
    expect(snap.streaming).toBe(false);
    expect(snap.warning).toBeNull();
  });

  test('Claude: streaming state and paragraph breaks are kept', async () => {
    await page.setContent(CLAUDE_STREAMING);
    const snap = await page.evaluate(readClaudeLatestReply);
    expect(snap.streaming).toBe(true);
    expect(snap.text).toBe('First paragraph.\n\nSecond');
  });

  test('ChatGPT: the power slider label is read from its aria-live status', async () => {
    await page.setContent(chatGptPowerMenu('Pro, 5 of 5.', 'Pro', 4));
    expect(await page.evaluate(readChatGptPowerSlider)).toEqual({
      label: 'Pro',
      step: 4,
      steps: 5,
      locked: false,
    });
    await page.setContent(chatGptPowerMenu('Extra High, 4 of 5.', 'Extra High', 3));
    expect((await page.evaluate(readChatGptPowerSlider))?.label).toBe('Extra High');
  });

  test('ChatGPT: the header label is the fallback when the status is unreadable', async () => {
    await page.setContent(chatGptPowerMenu('', 'Extra High', 3, 3));
    const state = await page.evaluate(readChatGptPowerSlider);
    expect(state?.label).toBe('Extra High');
    expect(state?.steps).toBe(4);
  });

  test('ChatGPT: no slider reads as null', async () => {
    await page.setContent('<!doctype html><html><body><div role="menu"></div></body></html>');
    expect(await page.evaluate(readChatGptPowerSlider)).toBeNull();
  });

  test('Grok: the answer body is the latest data-response-markdown', async () => {
    await page.setContent(GROK_CONVERSATION);
    const answers = await page.evaluate(
      (sel: string) =>
        (Array.from(document.querySelectorAll(sel)) as HTMLElement[]).map(e => e.innerText.trim()),
      GROK_ANSWER_BODY_SELECTOR,
    );
    expect(answers).toEqual(['PONG']);
  });
});

// ---------------------------------------------------------------------------
// Pure mappings
// ---------------------------------------------------------------------------

test.describe('UI drift 2026-12 — capability fallbacks', () => {
  test('ChatGPT: a plan without Pro is not_offered', () => {
    const notice = chatGptLevelFallbackNotice('deep-think', 'Pro Extended', 'Extra High', {
      plan: 'plus',
    });
    expect(notice.reason).toBe('not_offered');
    expect(notice.used).toBe('Extra High');
    expect(notice.message).toContain('plus');
  });

  test('ChatGPT: a plan with Pro, or an unknown plan, is quota_exhausted', () => {
    for (const plan of ['pro', 'promax', undefined]) {
      expect(chatGptLevelFallbackNotice('deep-think', 'Pro', 'Extra High', { plan }).reason).toBe(
        'quota_exhausted',
      );
    }
    expect(
      chatGptLevelFallbackNotice('deep-think', 'Pro', 'Extra High', { plan: 'plus', locked: true })
        .reason,
    ).toBe('quota_exhausted');
  });

  test('Gemini 4 picker: deep-think is Deeper analysis + High, reported as superseded', () => {
    const plan = planGeminiThinking('deep-think', GEMINI_4_ROWS);
    expect(plan.model).toBe('Deeper analysis');
    expect(plan.thinking).toBe('High');
    expect(plan.legacyRow).toBeUndefined();
    expect(plan.notice?.reason).toBe('superseded');
    expect(plan.notice?.requested).toBe('Deep Think');
  });

  test('Gemini 4 picker: deep-think uses Code & complex work when it is the only deep model', () => {
    const rows = GEMINI_4_ROWS.filter(r => !r.startsWith('Deeper analysis'));
    expect(planGeminiThinking('deep-think', rows).model).toBe('Code & complex work');
  });

  test('Gemini 4 picker: other levels set only the thinking level', () => {
    expect(planGeminiThinking('instant', GEMINI_4_ROWS)).toEqual({ thinking: 'Low' });
    expect(planGeminiThinking('think', GEMINI_4_ROWS)).toEqual({ thinking: 'Medium' });
    expect(planGeminiThinking('xthink', GEMINI_4_ROWS)).toEqual({ thinking: 'High' });
  });

  test('Gemini flat menu: a Deep Think row is still clicked directly', () => {
    const rows = [
      '3.1 Flash',
      '3.1 Pro',
      'Extended thinking Complex problem solving',
      'Deep Think Max parallel reasoning',
    ];
    expect(planGeminiThinking('deep-think', rows)).toEqual({ legacyRow: 'Deep Think' });
    expect(planGeminiThinking('instant', rows)).toEqual({ noop: true });
  });

  test('Gemini: a menu with neither is reported, not fatal', () => {
    const plan = planGeminiThinking('deep-think', ['Auto', 'Fast']);
    expect(plan.noop).toBe(true);
    expect(plan.notice?.reason).toBe('not_offered');
  });

  test('the result header names the fallback', () => {
    const notice = chatGptLevelFallbackNotice('deep-think', 'Pro', 'Extra High', { plan: 'pro' });
    expect(describeModelWithNotices(undefined, [notice])).toBe(
      'Extra High (Pro unavailable: quota_exhausted)',
    );
  });
});

// ---------------------------------------------------------------------------
// Capability cache
// ---------------------------------------------------------------------------

test.describe('capability cache', () => {
  let dir: string;
  test.beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), 'ah-capcache-'));
  });
  test.afterEach(() => {
    rmSync(dir, { recursive: true, force: true });
  });

  const now = new Date('2026-12-02T12:00:00Z');
  const proNotice = chatGptLevelFallbackNotice('deep-think', 'Pro', 'Extra High', { plan: 'pro' });

  test('records the account and puts a missing capability on cooldown', () => {
    recordCapabilityObservation(
      dir,
      'chatgpt',
      { account: { email: 'a@example.com', plan: 'pro' } },
      now,
    );
    recordCapabilityObservation(dir, 'chatgpt', { unavailable: [proNotice] }, now, 3600);
    const cache = readCapabilityCache(dir);
    expect(cache.services.chatgpt.account?.plan).toBe('pro');
    expect(cache.services.chatgpt.capabilities['deep-think']).toMatchObject({
      status: 'unavailable',
      reason: 'quota_exhausted',
      used: 'Extra High',
      cooldownUntil: '2026-12-02T13:00:00.000Z',
    });
    expect(isCapabilityInCooldown(cache, 'chatgpt', 'deep-think', now)).toBe(true);
    expect(
      isCapabilityInCooldown(cache, 'chatgpt', 'deep-think', new Date('2026-12-02T13:00:01Z')),
    ).toBe(false);
    expect(JSON.parse(readFileSync(join(dir, CAPABILITY_CACHE_FILE), 'utf8')).schemaVersion).toBe(
      1,
    );
  });

  test('a capability found working lifts its cooldown', () => {
    recordCapabilityObservation(dir, 'chatgpt', { unavailable: [proNotice] }, now);
    recordCapabilityObservation(dir, 'chatgpt', { available: ['deep-think'] }, now);
    expect(isCapabilityInCooldown(readCapabilityCache(dir), 'chatgpt', 'deep-think', now)).toBe(
      false,
    );
  });

  test('a superseded feature is not put on cooldown', () => {
    const plan = planGeminiThinking('deep-think', GEMINI_4_ROWS);
    recordCapabilityObservation(dir, 'gemini', { unavailable: [plan.notice!] }, now);
    expect(readCapabilityCache(dir).services.gemini.capabilities).toEqual({});
  });

  test('the cooldown is configurable and defaults to six hours', () => {
    expect(DEFAULT_CAPABILITY_COOLDOWN_SECS).toBe(21600);
    expect(capabilityCooldownSecs({})).toBe(21600);
    expect(capabilityCooldownSecs({ AH_CAPABILITY_COOLDOWN_SECS: '900' })).toBe(900);
    expect(capabilityCooldownSecs({ AH_CAPABILITY_COOLDOWN_SECS: 'soon' })).toBe(21600);
    expect(capabilityCooldownSecs({ AH_CAPABILITY_COOLDOWN_SECS: '0' })).toBe(21600);
  });

  test('a missing profile directory or unreadable file never throws', () => {
    expect(() =>
      recordCapabilityObservation(join(dir, 'absent'), 'chatgpt', { unavailable: [proNotice] }),
    ).not.toThrow();
    expect(readCapabilityCache(join(dir, 'absent'))).toEqual({ schemaVersion: 1, services: {} });
  });
});

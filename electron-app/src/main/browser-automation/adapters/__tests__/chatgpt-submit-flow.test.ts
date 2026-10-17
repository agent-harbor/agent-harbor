/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Regression tests for `ChatGptAdapter.submitPrompt`, the path behind
 * `ah ask --service chatgpt`, against a page reproducing the current
 * chatgpt.com conversation structure (see `chatgpt-answer-dom-fixtures.ts`).
 *
 * They cover the failures seen with long ChatGPT Pro runs:
 * - the final answer must be the whole new answer as Markdown, never a
 *   citation-chip fragment and never the previous answer of a continued
 *   conversation (`ah ask --session`);
 * - a composer that renders late must be waited for, not reported missing;
 * - the message must be entered in one operation, because a page busy with a
 *   multi-megabyte attachment answers keystrokes too slowly to type into.
 *
 * Real headless Chromium; pages are served from an https origin by request
 * routing so `navigator.clipboard` exists. No mocks of the code under test.
 */

import { test, expect } from '@playwright/test';
import type { Browser, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { ChatGptAdapter } from '../chatgpt/index.js';
import type { ChatStreamEvent } from '../types.js';
import {
  DEEP_ANSWER_HTML,
  DEEP_ANSWER_MARKDOWN,
  conversationTurn,
  fileChip,
  interactiveChatPage,
  type InteractiveChatPageOptions,
} from './chatgpt-answer-dom-fixtures.js';

const ORIGIN = 'https://chatgpt.test';

async function open(page: Page, options: InteractiveChatPageOptions): Promise<void> {
  const html = interactiveChatPage(options);
  await page.route(`${ORIGIN}/**`, route =>
    route.fulfill({ status: 200, contentType: 'text/html; charset=utf-8', body: html }),
  );
  await page.goto(`${ORIGIN}/c/fixture`);
}

async function submit(page: Page, prompt: string): Promise<ChatStreamEvent[]> {
  const adapter = new ChatGptAdapter();
  const events: ChatStreamEvent[] = [];
  for await (const event of adapter.submitPrompt(page.mainFrame(), prompt, { timeout: 60000 })) {
    events.push(event);
  }
  return events;
}

function completedContent(events: ChatStreamEvent[]): string {
  const completed = events.find(e => e.event === 'completed') as
    | (ChatStreamEvent & { content?: string })
    | undefined;
  expect(completed).toBeDefined();
  return completed?.content ?? '';
}

function deltas(events: ChatStreamEvent[]): string[] {
  return events
    .filter(e => e.event === 'text_delta')
    .map(e => (e as ChatStreamEvent & { content: string }).content);
}

test.describe('ChatGptAdapter.submitPrompt on the current chatgpt.com structure', () => {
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

  test('without a usable copy action, the final answer is the Markdown of the whole answer', async () => {
    await open(page, { answerHtml: DEEP_ANSWER_HTML });
    const events = await submit(page, 'Review the specification.');
    expect(completedContent(events)).toBe(DEEP_ANSWER_MARKDOWN);
  });

  test("with a copy action, the final answer is ChatGPT's own copy output of the new turn", async () => {
    await open(page, { answerHtml: DEEP_ANSWER_HTML, copyMode: 'write' });
    const events = await submit(page, 'Review the specification.');
    const content = completedContent(events);
    expect(content.startsWith('COPIED(0): Overall assessment')).toBe(true);
    expect(content).not.toContain('Pasted text');
  });

  test('a continued conversation never returns or streams the previous answer', async () => {
    // `ah ask --session <id>` opens a thread whose last answer is still on the
    // page; the old extractor streamed it (as "(3)") before the new turn.
    const previous = conversationTurn({
      index: 0,
      prompt: 'Earlier question',
      answerHtml: `<p><span>Previous long answer that must not be returned.</span>${fileChip(0, 3)}</p>`,
    });
    await open(page, {
      priorTurns: [previous],
      answerHtml: '<p><span>The repeated answer.</span></p>',
      copyMode: 'write',
    });
    const events = await submit(page, 'Please repeat your previous answer.');
    expect(completedContent(events)).toBe('COPIED(1): The repeated answer.');
    for (const delta of deltas(events)) {
      expect(delta).not.toContain('Previous long answer');
      expect(delta).not.toContain('(3)');
    }
  });

  test('waits for a composer that renders after the selector default of 10s', async () => {
    test.setTimeout(90000);
    await open(page, { answerHtml: '<p><span>Late but fine.</span></p>', composerDelayMs: 11000 });
    const events = await submit(page, 'Continue.');
    expect(completedContent(events)).toBe('Late but fine.');
  });

  test('enters the question in one operation when the page answers keystrokes slowly', async () => {
    // A busy page (here: 2s per keydown) made key-by-key typing of a short
    // question exceed its 60s timeout after a multi-megabyte paste.
    test.setTimeout(60000);
    await open(page, {
      answerHtml: '<p><span>Reviewed.</span></p>',
      slowKeydownMs: 2000,
    });
    const question = 'Do you see any errors or inconsistencies in the attached document?';
    const attachment = '# Bundle\n\n' + 'Synthetic content line.\n'.repeat(1000);
    const started = Date.now();
    const events = await submit(page, `${attachment}\n\n---\n\n${question}`);
    expect(Date.now() - started).toBeLessThan(45000);
    expect(completedContent(events)).toBe('Reviewed.');
    const sent = await page.evaluate(
      () => (window as unknown as { __sent: { prompt: string; attached: number } }).__sent,
    );
    expect(sent.prompt).toBe(question);
    expect(sent.attached).toBeGreaterThan(12000);
  });

  test('keeps trying to send while the send button ignores clicks', async () => {
    // ChatGPT disables send while a pasted attachment is processed; a single
    // click then went unnoticed and the poll waited out the whole timeout.
    test.setTimeout(90000);
    await open(page, { answerHtml: '<p><span>Sent at last.</span></p>', sendDisabledMs: 12000 });
    const events = await submit(page, 'Review the attachment.');
    expect(completedContent(events)).toBe('Sent at last.');
    const clicks = await page.evaluate(
      () => (window as unknown as { __sendClicks: number }).__sendClicks,
    );
    expect(clicks).toBeGreaterThan(1);
  });
});

test.describe('ChatGptAdapter.streamDelta', () => {
  test('holds back the closing fence of a code block that is still growing', () => {
    let state = ChatGptAdapter.streamDelta('', '## Code\n\n```python\nprin\n```');
    expect(state).toEqual({
      text: '## Code\n\n```python\nprin',
      streamed: '## Code\n\n```python\nprin',
    });
    state = ChatGptAdapter.streamDelta(state.streamed, '## Code\n\n```python\nprint(1)\n```');
    expect(state.text).toBe('t(1)');
    state = ChatGptAdapter.streamDelta(
      state.streamed,
      '## Code\n\n```python\nprint(1)\n```\n\nDone.',
    );
    expect(state.text).toBe('\n```\n\nDone.');
  });

  test('prints nothing for a snapshot that rewrites what was printed', () => {
    const state = ChatGptAdapter.streamDelta('Old text', 'New text');
    expect(state).toEqual({ text: '', streamed: 'New text' });
  });
});

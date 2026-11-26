/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A submit whose wait for the answer runs out is reported as a timeout, never
 * as a completed answer.
 *
 * `StreamCompletedEvent` is documented as the "Event emitted when streaming
 * completes successfully" (`../types.ts`), and the adapter design
 * (`../docs/ChatServiceAdapter.status.md` § "waitForStreamingComplete") throws
 * `ChatError('Timeout', 'Streaming did not complete in time')` when the wait
 * runs out. A consumer (`automation-rpc.ts` `handleSubmitResearchBrief`, and
 * through it `ah ask`) treats `completed` as success and returns its content.
 * So an adapter that ends its wait on the deadline must say so: a `failed`
 * event with `errorCode: 'Timeout'`, or a thrown `ChatError` with code
 * `Timeout`. Either is accepted here; a `completed` event is not.
 *
 * Each property is checked with a control: the same page answering quickly
 * completes normally, so a failure is the timeout path and not the fixture.
 *
 * Real headless Chromium against synthetic pages (the ChatGPT conversation
 * fixture of `chatgpt-answer-dom-fixtures.ts`, and an inline Gemini page with
 * the same structure as the mock server of `gemini-adapter.test.ts`). The
 * pages stand in for the live services, which a unit test must not contact;
 * the adapter code under test is not mocked.
 */

import { test, expect } from '@playwright/test';
import type { Browser, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { ChatGptAdapter } from '../chatgpt/index.js';
import { GeminiAdapter } from '../gemini/index.js';
import type { ChatStreamEvent, DeliveryRecord } from '../types.js';
import { createHash } from 'node:crypto';
import { interactiveChatPage } from './chatgpt-answer-dom-fixtures.js';

/** What one submit produced: its events, and the error it threw, if any. */
interface SubmitOutcome {
  events: ChatStreamEvent[];
  thrown?: { code?: string; message: string };
}

async function collect(generator: AsyncGenerator<ChatStreamEvent>): Promise<SubmitOutcome> {
  const events: ChatStreamEvent[] = [];
  try {
    for await (const event of generator) {
      events.push(event);
    }
    return { events };
  } catch (error) {
    const e = error as { code?: string; message?: string };
    return { events, thrown: { code: e.code, message: String(e.message ?? error) } };
  }
}

/** The content of the `completed` event, or `undefined` when there is none. */
function completedContent(outcome: SubmitOutcome): string | undefined {
  const completed = outcome.events.find(e => e.event === 'completed') as
    | (ChatStreamEvent & { content?: string })
    | undefined;
  return completed === undefined ? undefined : (completed.content ?? '');
}

/**
 * The timeout property: no `completed` event, and the timeout is reported as a
 * `failed` event with `errorCode: 'Timeout'` or as a thrown `Timeout` error.
 */
function expectReportedAsTimeout(outcome: SubmitOutcome): void {
  const content = completedContent(outcome);
  expect(
    content,
    `a timed-out submit was reported as completed, with content ${JSON.stringify(content)}`,
  ).toBeUndefined();
  const failed = outcome.events.find(e => e.event === 'failed') as
    | (ChatStreamEvent & { errorCode?: string })
    | undefined;
  const reported = failed?.errorCode === 'Timeout' || outcome.thrown?.code === 'Timeout';
  expect(reported, 'the timeout was not reported as a Timeout').toBe(true);
}

const CHATGPT_ORIGIN = 'https://chatgpt.test';
const GEMINI_ORIGIN = 'https://gemini.test';

async function openChatGpt(
  page: Page,
  streamMs: number,
  answer: string,
  answerDelayMs?: number,
): Promise<void> {
  const html = interactiveChatPage({
    answerHtml: `<p><span>${answer}</span></p>`,
    streamMs,
    answerDelayMs,
  });
  await page.route(`${CHATGPT_ORIGIN}/**`, route =>
    route.fulfill({ status: 200, contentType: 'text/html; charset=utf-8', body: html }),
  );
  await page.goto(`${CHATGPT_ORIGIN}/c/fixture`);
}

/**
 * A minimal Gemini conversation page: a contenteditable composer, a send
 * button, a stop button shown while "generating", and a model turn whose text
 * grows one word every `wordDelayMs` (or appears whole after
 * `responseDelayMs` when `wordDelayMs` is 0). Same structure as the mock
 * server page of `gemini-adapter.test.ts`.
 */
function geminiPage(options: { answer: string; wordDelayMs: number; responseDelayMs: number }) {
  return `<!doctype html><html><body>
<div id="messages"></div>
<div contenteditable="true" role="textbox" aria-label="Enter a prompt here" class="ql-editor" id="prompt"></div>
<button aria-label="Send message" id="send">Send</button>
<button aria-label="Stop response" data-testid="stop-button" id="stop" style="display:none">Stop</button>
<script>
(() => {
  const ANSWER = ${JSON.stringify(options.answer)};
  const WORD_DELAY = ${options.wordDelayMs};
  const RESPONSE_DELAY = ${options.responseDelayMs};
  const messages = document.getElementById('messages');
  const prompt = document.getElementById('prompt');
  const stop = document.getElementById('stop');
  document.getElementById('send').addEventListener('click', () => {
    const text = prompt.textContent;
    if (!text) return;
    const user = document.createElement('div');
    user.className = 'message';
    user.setAttribute('data-message-role', 'user');
    user.textContent = text;
    messages.appendChild(user);
    prompt.textContent = '';
    stop.style.display = 'block';
    const model = document.createElement('div');
    model.className = 'message';
    model.setAttribute('data-message-role', 'model');
    messages.appendChild(model);
    if (WORD_DELAY > 0) {
      const words = ANSWER.split(/\\s+/);
      let shown = 0;
      const timer = setInterval(() => {
        if (shown >= words.length) { clearInterval(timer); stop.style.display = 'none'; return; }
        shown++;
        model.textContent = words.slice(0, shown).join(' ');
      }, WORD_DELAY);
    } else {
      setTimeout(() => { model.textContent = ANSWER; stop.style.display = 'none'; }, RESPONSE_DELAY);
    }
  });
})();
</script></body></html>`;
}

async function openGemini(
  page: Page,
  options: { answer: string; wordDelayMs: number; responseDelayMs: number },
): Promise<void> {
  const html = geminiPage(options);
  await page.route(`${GEMINI_ORIGIN}/**`, route =>
    route.fulfill({ status: 200, contentType: 'text/html; charset=utf-8', body: html }),
  );
  await page.goto(`${GEMINI_ORIGIN}/app`);
}

const LONG_ANSWER =
  'Partial findings one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty end.';

test.describe('a submit whose wait runs out is reported as a timeout', () => {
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

  test('ChatGPT: an answer still generating at the deadline is not returned as completed', async () => {
    test.setTimeout(60000);
    // The stop button stays visible for ten minutes: the turn never settles.
    await openChatGpt(page, 600000, 'Partial findings so far.');
    const deliveries: DeliveryRecord[] = [];
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), 'Review the specification.', {
        timeout: 8000,
        onDelivery: record => deliveries.push(record),
      }),
    );
    expectReportedAsTimeout(outcome);
    // What was sent is on record even though the submit failed.
    expect(deliveries).toEqual([
      {
        attachments: [],
        message: {
          chars: 25,
          sha256: createHash('sha256').update('Review the specification.').digest('hex'),
        },
      },
    ]);
  });

  test('ChatGPT: no answer by the deadline is not returned as an empty completed answer', async () => {
    test.setTimeout(60000);
    // The page never renders an answer and shows no generating signal, so the
    // adapter's no-response window ends the wait.
    await openChatGpt(page, 600, 'Too late.', 600000);
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), 'Review the specification.', {
        timeout: 6000,
      }),
    );
    expectReportedAsTimeout(outcome);
  });

  test('ChatGPT control: an answer that settles before the deadline completes', async () => {
    test.setTimeout(60000);
    await openChatGpt(page, 600, 'Settled answer.');
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), 'Review the specification.', {
        timeout: 30000,
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    expect(completedContent(outcome)).toBe('Settled answer.');
  });

  test('Gemini: an answer still streaming at the deadline is not returned as completed', async () => {
    test.setTimeout(60000);
    // One word a second, 25 words: about a fifth has rendered at the deadline.
    await openGemini(page, { answer: LONG_ANSWER, wordDelayMs: 1000, responseDelayMs: 0 });
    const deliveries: DeliveryRecord[] = [];
    const outcome = await collect(
      new GeminiAdapter().submitPrompt(page.mainFrame(), 'Review the specification.', {
        timeout: 6000,
        onDelivery: record => deliveries.push(record),
      }),
    );
    expectReportedAsTimeout(outcome);
    // What was sent is on record even though the submit failed.
    expect(deliveries).toEqual([
      {
        attachments: [],
        message: {
          chars: 25,
          sha256: createHash('sha256').update('Review the specification.').digest('hex'),
        },
      },
    ]);
  });

  test('Gemini: no answer by the deadline is not returned as an empty completed answer', async () => {
    test.setTimeout(60000);
    await openGemini(page, { answer: 'Too late.', wordDelayMs: 0, responseDelayMs: 600000 });
    const outcome = await collect(
      new GeminiAdapter().submitPrompt(page.mainFrame(), 'Review the specification.', {
        timeout: 5000,
      }),
    );
    expectReportedAsTimeout(outcome);
  });

  test('Gemini control: an answer that settles before the deadline completes', async () => {
    test.setTimeout(60000);
    await openGemini(page, { answer: LONG_ANSWER, wordDelayMs: 10, responseDelayMs: 0 });
    const outcome = await collect(
      new GeminiAdapter().submitPrompt(page.mainFrame(), 'Review the specification.', {
        timeout: 30000,
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    expect(completedContent(outcome)).toBe(LONG_ANSWER);
  });
});

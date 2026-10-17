/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the ChatGPT answer reader (`chatgpt/answer-dom.ts`), which `ah ask`
 * uses to return the latest answer as Markdown.
 *
 * The reader runs inside the page, so it is exercised in real headless
 * Chromium against static markup reproducing a live ChatGPT Pro ("deep
 * think") conversation (see `chatgpt-answer-dom-fixtures.ts`). Pages are served
 * from an https origin through request routing, because `navigator.clipboard`
 * only exists in secure contexts. No mocks of the code under test.
 */

import { test, expect } from '@playwright/test';
import type { Browser, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import {
  chooseChatGptAnswer,
  markChatGptPriorAnswers,
  readChatGptAnswer,
  tidyCopiedMarkdown,
  MIN_COPY_TO_DOM_LENGTH_RATIO,
} from '../chatgpt/answer-dom.js';
import {
  DEEP_ANSWER_HTML,
  DEEP_ANSWER_MARKDOWN,
  conversationPage,
  conversationTurn,
  fakeCopySerializerScript,
  fileChip,
} from './chatgpt-answer-dom-fixtures.js';

const ORIGIN = 'https://chatgpt.test';
const PRIOR = 'data-ah-prior-answer';

async function open(page: Page, html: string): Promise<void> {
  await page.unroute('**/*').catch(() => undefined);
  await page.route(`${ORIGIN}/**`, route =>
    route.fulfill({ status: 200, contentType: 'text/html; charset=utf-8', body: html }),
  );
  await page.goto(`${ORIGIN}/c/fixture`);
}

const deepTurn = (index = 0) =>
  conversationTurn({
    index,
    prompt: 'Do you see any errors in the attached specifications?',
    answerHtml: DEEP_ANSWER_HTML,
    worked: 'Worked for 18m 41s',
  });

test.describe('readChatGptAnswer (real Chromium)', () => {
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

  test('returns the whole deep-think answer, not its trailing citation chip', async () => {
    // Regression: the old extractor treated `[data-markdown-copy="contents"]`
    // citation chips as answer blocks and returned the last one minus its
    // "Pasted text" label, i.e. "(9)".
    await open(page, conversationPage([deepTurn()]));
    const read = await page.evaluate(readChatGptAnswer, {});
    expect(read.markdown).not.toBe('(9)');
    expect(read.markdown.startsWith('# Overall assessment')).toBe(true);
    expect(read.markdown.endsWith('Fix the contradictions first.')).toBe(true);
    expect(read.thinking).toBe(false);
  });

  test('converts the answer to GitHub-flavoured Markdown', async () => {
    await open(page, conversationPage([deepTurn()]));
    const read = await page.evaluate(readChatGptAnswer, {});
    expect(read.markdown).toBe(DEEP_ANSWER_MARKDOWN);
  });

  test('drops file-citation chips and the hidden labels, keeps web citations as links', async () => {
    await open(page, conversationPage([deepTurn()]));
    const { markdown } = await page.evaluate(readChatGptAnswer, {});
    expect(markdown).not.toContain('Pasted text');
    expect(markdown).not.toContain('(9)');
    expect(markdown).not.toContain('ChatGPT said:');
    expect(markdown).not.toContain('Worked for');
    expect(markdown).toContain('[Example Docs](https://docs.example.org/replication)');
  });

  test('emits each formula once, as TeX', async () => {
    await open(page, conversationPage([deepTurn()]));
    const { markdown } = await page.evaluate(readChatGptAnswer, {});
    expect(markdown).toContain('$\\tfrac{1}{2}P$');
    expect(markdown).toContain('$$\nP(150) = 1400\n$$');
    // The aria-hidden rendered glyphs must not be emitted next to the TeX.
    expect(markdown).not.toContain('P(150)=1400');
    expect(markdown).not.toContain('21​P');
  });

  test('a web-citation chip ending the answer is not mistaken for the answer', async () => {
    // Regression for the temporary-chat run that returned only "ZITADEL".
    const answer =
      `<p class="Paragraph-kKnbIo"><span>Users belong to one organization.</span>` +
      `<span class="contents" data-chatgpt-copy-reference="0" data-markdown-copy="contents">` +
      `<a data-testid="chatgpt-citation" href="https://zitadel.example/docs"><span>ZITADEL</span></a></span></p>`;
    await open(
      page,
      conversationPage([conversationTurn({ index: 0, prompt: 'q', answerHtml: answer })]),
    );
    const { markdown } = await page.evaluate(readChatGptAnswer, {});
    expect(markdown).toBe(
      'Users belong to one organization. [ZITADEL](https://zitadel.example/docs)',
    );
  });

  test('reads only the newest answer that postdates the prior-answer marker', async () => {
    const old = conversationTurn({
      index: 0,
      prompt: 'first',
      answerHtml: `<p><span>Old answer.</span>${fileChip(0)}</p>`,
    });
    await open(page, conversationPage([old]));
    const marked = await page.evaluate(markChatGptPriorAnswers, PRIOR);
    expect(marked).toBeGreaterThan(0);

    // Before the new answer exists, nothing is read — not the old answer.
    const before = await page.evaluate(readChatGptAnswer, { priorMarker: PRIOR });
    expect(before.markdown).toBe('');

    await page.evaluate(
      html => {
        document.getElementById('thread')!.insertAdjacentHTML('beforeend', html);
      },
      conversationTurn({
        index: 1,
        prompt: 'second',
        answerHtml: '<p><span>New answer.</span></p>',
      }),
    );
    const after = await page.evaluate(readChatGptAnswer, { priorMarker: PRIOR });
    expect(after.markdown).toBe('New answer.');
  });

  test('a prior answer re-rendered without the marker attribute is still skipped', async () => {
    // Live chatgpt.com re-renders the existing turns after a send: the old
    // answer streamed again during `ah ask --session` because the fresh nodes
    // lacked the attribute. Their identity keys are what survives.
    const old = conversationTurn({
      index: 0,
      prompt: 'first',
      answerHtml: '<p><span>Old answer.</span></p>',
    });
    await open(page, conversationPage([old]));
    await page.evaluate(markChatGptPriorAnswers, PRIOR);
    await page.evaluate(html => {
      document.getElementById('thread')!.innerHTML = html;
    }, old);
    const read = await page.evaluate(readChatGptAnswer, { priorMarker: PRIOR });
    expect(read.markdown).toBe('');
  });

  test('a reasoning-only turn reads as empty and reports thinking (older page layout)', async () => {
    const html =
      `<!doctype html><html><body><div data-message-author-role="assistant">` +
      `<div class="markdown result-thinking"><p>Thinking about the request</p></div>` +
      `</div></body></html>`;
    await open(page, html);
    const read = await page.evaluate(readChatGptAnswer, {});
    expect(read).toEqual({ markdown: '', thinking: true });
  });

  test('older page layout: answer block after a reasoning block, legacy file chip removed', async () => {
    const html =
      `<!doctype html><html><body><article data-testid="conversation-turn-2">` +
      `<div data-message-author-role="assistant">` +
      `<div class="markdown result-thinking"><p>Thought for 5s</p></div>` +
      `<div class="markdown prose"><h3>Answer</h3><p>Use <code>git switch</code>.<span>Pasted markdown</span></p>` +
      `<pre><div><div class="flex items-center">bash</div><div><button>Copy code</button></div></div><div><code class="hljs language-bash">git switch main\n</code></div></pre>` +
      `</div></div></article></body></html>`;
    await open(page, html);
    const { markdown } = await page.evaluate(readChatGptAnswer, {});
    expect(markdown).toBe('### Answer\n\nUse `git switch`.\n\n```bash\ngit switch main\n```');
  });

  test('a plain-text assistant message is returned as is', async () => {
    await open(
      page,
      `<!doctype html><html><body><div data-message-author-role="assistant">The answer is 4.</div></body></html>`,
    );
    const { markdown } = await page.evaluate(readChatGptAnswer, {});
    expect(markdown).toBe('The answer is 4.');
  });

  for (const mode of ['write', 'writeText', 'event'] as const) {
    test(`copy: captures ChatGPT's own copy output (${mode}) with file chips excluded`, async () => {
      await open(page, conversationPage([deepTurn()], fakeCopySerializerScript(mode)));
      const read = await page.evaluate(readChatGptAnswer, { copy: true });
      expect(read.copyError).toBeUndefined();
      expect(read.copied?.startsWith('COPIED(0): Overall assessment')).toBe(true);
      // The chips were marked excluded while ChatGPT serialized the answer ...
      expect(read.copied).not.toContain('Pasted text');
      // ... but web citations were left for it to render.
      expect(read.copied).toContain('Example Docs');
      // ... and the page was left as it was found.
      const after = await page.evaluate(() => ({
        hosts: Array.from(document.querySelectorAll('[data-chatgpt-copy-reference]'), el =>
          el.getAttribute('data-markdown-copy'),
        ),
        ownWrite: Object.prototype.hasOwnProperty.call(navigator.clipboard, 'write'),
        ownWriteText: Object.prototype.hasOwnProperty.call(navigator.clipboard, 'writeText'),
      }));
      expect(new Set(after.hosts)).toEqual(new Set(['contents']));
      expect(after.ownWrite).toBe(false);
      expect(after.ownWriteText).toBe(false);
    });
  }

  test('copy: uses the Copy button of the answer being read, not of another turn', async () => {
    const first = conversationTurn({
      index: 0,
      prompt: 'first',
      answerHtml: '<p><span>First answer, which is long enough.</span></p>',
    });
    const second = conversationTurn({
      index: 1,
      prompt: 'second',
      answerHtml: '<p><span>Second answer.</span></p>',
    });
    await open(page, conversationPage([first, second], fakeCopySerializerScript('write')));
    const read = await page.evaluate(readChatGptAnswer, { copy: true });
    expect(read.copied).toBe('COPIED(1): Second answer.');
  });

  test('copy: reports why when there is no Copy button, and the DOM conversion is used', async () => {
    const html = `<!doctype html><html><body><div data-message-author-role="assistant"><div class="markdown"><p>Only text.</p></div></div></body></html>`;
    await open(page, html);
    const read = await page.evaluate(readChatGptAnswer, { copy: true });
    expect(read.copied).toBeUndefined();
    expect(read.copyError).toBe('copy button not found');
    expect(chooseChatGptAnswer(read)).toBe('Only text.');
  });

  test('copy: a Copy button that writes nothing falls back to the DOM conversion', async () => {
    await open(page, conversationPage([deepTurn()], fakeCopySerializerScript('none')));
    const read = await page.evaluate(readChatGptAnswer, { copy: true, copyTimeoutMs: 300 });
    expect(read.copyError).toBe('copy action wrote nothing');
    expect(chooseChatGptAnswer(read)).toBe(DEEP_ANSWER_MARKDOWN);
  });
});

test.describe('chooseChatGptAnswer', () => {
  const markdown = 'x'.repeat(1000);

  test('prefers the copy output when it is plausibly the whole answer', () => {
    const copied = 'y'.repeat(Math.ceil(1000 * MIN_COPY_TO_DOM_LENGTH_RATIO));
    expect(chooseChatGptAnswer({ markdown, copied, thinking: false })).toBe(copied);
  });

  test('rejects a copy output far shorter than the answer', () => {
    expect(
      chooseChatGptAnswer({ markdown, copied: 'Do you see any errors?', thinking: false }),
    ).toBe(markdown);
  });

  test('uses whichever exists when the other is empty', () => {
    expect(chooseChatGptAnswer({ markdown: '', copied: 'copy', thinking: false })).toBe('copy');
    expect(chooseChatGptAnswer({ markdown: 'dom', copied: '  ', thinking: false })).toBe('dom');
    expect(chooseChatGptAnswer({ markdown: '', thinking: false })).toBe('');
  });

  test('removes the spaces left by excluded chips but keeps hard line breaks', () => {
    // As captured from chatgpt.com: excluded chips leave "release gate.  " at
    // the end of a paragraph.
    const copied = 'Line one  \nline two.\n\nThe release gate.  \n\nLast. ';
    expect(tidyCopiedMarkdown(copied)).toBe('Line one  \nline two.\n\nThe release gate.\n\nLast.');
    expect(chooseChatGptAnswer({ markdown: 'x'.repeat(10), copied, thinking: false })).toBe(
      'Line one  \nline two.\n\nThe release gate.\n\nLast.',
    );
  });
});

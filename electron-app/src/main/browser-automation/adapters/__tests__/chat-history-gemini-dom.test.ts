/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the Gemini DOM-to-Markdown fallback (`extractGeminiDomTurns`).
 *
 * The extractor runs inside the page, so it is exercised in real headless
 * Chromium against static markup. The markup reproduces the structure of a
 * live gemini.google.com conversation (custom elements, class names, the
 * hidden "You said" label, code-block headers, citation footnotes and source
 * chips), reduced to what matters and filled with invented content. No mocks.
 *
 * Gemini builds its DOM programmatically; parsed markup must avoid block
 * elements inside `<p>` (the HTML parser would close the paragraph there),
 * so the source chip uses `<span>` where the live page has `<div>`.
 */

import { test, expect } from '@playwright/test';
import type { Browser, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { extractGeminiDomTurns, normalizeGeminiDomTurns } from '../../chat-history/gemini-dom.js';

const BUTTONS =
  '<div class="buttons"><gem-icon-button><button aria-label="Copy code"><mat-icon fonticon="copy"></mat-icon></button></gem-icon-button></div>';

const PAGE_HTML = `<!doctype html><html><body><main>
<user-query><span class="user-query-container"><div class="query-text gds-body-l" dir="ltr">
  <h5 class="cdk-visually-hidden screen-reader-user-query-label"><span>You said</span> Compare the tools. </h5>
  <p class="query-text-line"> Compare tmux and zellij. </p>
  <p class="query-text-line"> Keep it short. </p>
</div></span><gem-icon-button><button>Copy prompt</button></gem-icon-button></user-query>
<model-response><response-container><div class="markdown markdown-main-panel" id="model-response-message-content">
  <p>Both split the screen, but <b>keys differ</b> in <i>important</i> ways.</p>
  <h3>Shortcuts</h3>
  <p><span class="citation-1">Prefix keys come from screen.<source-footnote><sup class="superscript" data-turn-source-index="1"></sup></source-footnote></span><sources-carousel-inline><source-inline-chip><span class="source-inline-chip-container"><button aria-label="View source details"><span class="source-label-container"><span class="source-title">example.org</span></span></button></span></source-inline-chip></sources-carousel-inline></p>
  <table-block><div class="table-content md-content"><table>
    <thead><tr><th><span>Action</span></th><th><span>tmux</span></th><th><span>zellij</span></th></tr></thead>
    <tbody><tr><td><span><b>Split</b></span></td><td><span><code>Prefix %</code></span></td><td><span>a | b</span></td></tr></tbody>
  </table></div></table-block>
  <response-element><code-block><div class="code-block"><div class="code-block-decoration header-formatted"><span>Bash</span>${BUTTONS}</div>
    <pre><code role="text" data-test-id="code-content" class="code-container formatted"><span class="hljs-built_in">tmux</span> new -s demo
tmux attach -t demo
</code></pre></div></code-block></response-element>
  <response-element><code-block><div class="code-block"><div class="code-block-decoration header-formatted"><span>Code snippet</span>${BUTTONS}</div>
    <pre><code>layout { pane }</code></pre></div></code-block></response-element>
  <ul><li><p>First <code>item</code></p><ul><li><p>Nested item</p></li></ul></li><li><p>Second item</p></li></ul>
  <ol start="3"><li><p>Third</p></li><li><p>Fourth</p></li></ol>
  <p>See <a href="https://www.google.com/url?q=https://example.org/docs&amp;sa=D">the docs</a>.<br>New line.</p>
  <blockquote><p>Quoted advice.</p></blockquote>
  <hr>
</div></response-container>
<message-actions><button>Thumbs up</button></message-actions>
<sources-list><span>Sources panel</span></sources-list>
</model-response>
</main></body></html>`;

test.describe('extractGeminiDomTurns (real Chromium)', () => {
  let browser: Browser;
  let page: Page;

  test.beforeAll(async () => {
    browser = await launchTestBrowser();
    page = await browser.newPage();
    await page.setContent(PAGE_HTML);
  });

  test.afterAll(async () => {
    await browser?.close();
  });

  test('keeps user line breaks and drops the hidden label', async () => {
    const turns = await page.evaluate(extractGeminiDomTurns);
    expect(turns[0]).toEqual({
      role: 'user',
      content: 'Compare tmux and zellij.\nKeep it short.',
      citations: [],
    });
  });

  test('converts the reply to GitHub-flavoured Markdown', async () => {
    const turns = await page.evaluate(extractGeminiDomTurns);
    expect(turns).toHaveLength(2);
    expect(turns[1].content).toBe(
      [
        'Both split the screen, but **keys differ** in *important* ways.',
        '',
        '### Shortcuts',
        '',
        'Prefix keys come from screen.\\[1\\]',
        '',
        '| Action | tmux | zellij |',
        '| --- | --- | --- |',
        '| **Split** | `Prefix %` | a \\| b |',
        '',
        '```bash',
        'tmux new -s demo',
        'tmux attach -t demo',
        '```',
        '',
        '```',
        'layout { pane }',
        '```',
        '',
        '- First `item`',
        '',
        '  - Nested item',
        '- Second item',
        '',
        '3. Third',
        '4. Fourth',
        '',
        'See [the docs](https://www.google.com/url?q=https://example.org/docs&sa=D).\\',
        'New line.',
        '',
        '> Quoted advice.',
        '',
        '---',
      ].join('\n'),
    );
    expect(turns[1].citations).toEqual([{ index: 1, title: 'example.org' }]);
  });

  test('normalizes links and closes the reply with its sources', async () => {
    const turns = normalizeGeminiDomTurns(await page.evaluate(extractGeminiDomTurns));
    expect(turns[1].content).toContain('See [the docs](https://example.org/docs).');
    expect(turns[1].content.endsWith('---\n\n**Sources**\n\n1. example.org')).toBe(true);
    expect(turns[1].citations).toEqual([{ index: 1, title: 'example.org' }]);
    expect(turns[0]).toEqual({ role: 'user', content: 'Compare tmux and zellij.\nKeep it short.' });
  });
});
